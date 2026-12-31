//! Verify backend durability and layout inside a serialized initialization window.
use super::*;

pub(super) fn open(
    settings: &PostgresConfig,
    initialize: bool,
    layout: &Layout,
) -> store_db::Result<Client> {
    let client = connect(settings)?;
    client.set_deadline(Some(Instant::now() + settings.operation_timeout));
    check_server(&client)?;
    client.batch_execute(&format!(
            "SET client_min_messages=notice; SET synchronous_commit=on; SET lock_timeout='{}ms'; SET statement_timeout='{}ms'; SET idle_in_transaction_session_timeout='{}ms';",
            settings.lock_timeout.as_millis(), settings.statement_timeout.as_millis(), settings.operation_timeout.as_millis()
        )).map_err(pg_error)?;
    client.batch_execute("BEGIN").map_err(pg_error)?;
    lock_layout(&client, settings, initialize)?;
    select_schema(&client, settings, initialize)?;
    initialize_schema(&client, settings, initialize, layout)?;
    check_layout(&client, layout)?;
    client.commit().map_err(commit_error)?;
    client.set_deadline(None);
    Ok(client)
}

fn lock_layout(
    client: &Client,
    settings: &PostgresConfig,
    initialize: bool,
) -> store_db::Result<()> {
    // Open only inspects layout and can coexist with active run writers.
    // Initialization retains the exclusive gate across DDL and validation.
    let lock = if initialize {
        "SELECT pg_advisory_xact_lock(hashtextextended(current_database() || ':' || $1, 1213484107))"
    } else {
        "SELECT pg_advisory_xact_lock_shared(hashtextextended(current_database() || ':' || $1, 1213484107))"
    };
    client
        .query_one(lock, &[&settings.schema])
        .map_err(pg_error)?;
    Ok(())
}

fn connect(settings: &PostgresConfig) -> store_db::Result<Client> {
    let mut options: tokio_postgres::Config =
        settings.connection.parse().map_err(|_| Error::Invalid)?;
    options.connect_timeout(settings.connect_timeout);
    if options.get_ssl_mode() != postgres::config::SslMode::Disable {
        options.ssl_mode(postgres::config::SslMode::Require);
    }
    // The driver takes a TLS factory even when SSL is explicitly disabled.
    // Only that unused factory may be shared. New TLS connections must pick
    // up the current trust configuration.
    static UNUSED: OnceLock<native_tls::TlsConnector> = OnceLock::new();
    let build = || {
        native_tls::TlsConnector::builder()
            .build()
            .map_err(|_| Error::Database)
    };
    let tls = if options.get_ssl_mode() == postgres::config::SslMode::Disable {
        if let Some(factory) = UNUSED.get() {
            factory.clone()
        } else {
            let factory = build()?;
            let _ = UNUSED.set(factory.clone());
            factory
        }
    } else {
        build()?
    };
    let client = Client::connect(
        options,
        postgres_native_tls::MakeTlsConnector::new(tls),
        settings.connect_timeout,
        settings.statement_timeout,
    )
    .map_err(pg_error)?;
    Ok(client)
}

fn check_server(client: &Client) -> store_db::Result<()> {
    let version: i32 = client
        .query_one("SELECT current_setting('server_version_num')::int", &[])
        .map_err(pg_error)?
        .get(0);
    let readonly: String = client
        .query_one("SHOW transaction_read_only", &[])
        .map_err(pg_error)?
        .get(0);
    let fsync: String = client
        .query_one("SHOW fsync", &[])
        .map_err(pg_error)?
        .get(0);
    let encoding: String = client
        .query_one("SHOW server_encoding", &[])
        .map_err(pg_error)?
        .get(0);
    if version < 160000 || readonly != "off" || fsync != "on" || encoding != "UTF8" {
        return Err(Error::Invalid);
    }
    Ok(())
}

fn select_schema(
    client: &Client,
    settings: &PostgresConfig,
    initialize: bool,
) -> store_db::Result<()> {
    let exists: bool = client
        .query_one(
            "SELECT EXISTS(SELECT 1 FROM pg_namespace WHERE nspname=$1)",
            &[&settings.schema],
        )
        .map_err(pg_error)?
        .get(0);
    if !exists {
        if !initialize {
            return Err(Error::Schema);
        }
        client
            .batch_execute(&format!("CREATE SCHEMA \"{}\"", settings.schema))
            .map_err(pg_error)?;
    }
    client
        .batch_execute(&format!(
            "SET search_path TO \"{}\", pg_catalog",
            settings.schema
        ))
        .map_err(pg_error)?;
    Ok(())
}

fn initialize_schema(
    client: &Client,
    settings: &PostgresConfig,
    initialize: bool,
    layout: &Layout,
) -> store_db::Result<()> {
    let recognized: bool = client
        .query_one("SELECT to_regclass('htlk_metadata') IS NOT NULL", &[])
        .map_err(pg_error)?
        .get(0);
    if !recognized {
        let objects: i64 = client.query_one("SELECT (SELECT count(*) FROM pg_class WHERE relnamespace=n.oid)+(SELECT count(*) FROM pg_proc WHERE pronamespace=n.oid)+(SELECT count(*) FROM pg_type WHERE typnamespace=n.oid) FROM pg_namespace n WHERE nspname=$1", &[&settings.schema]).map_err(pg_error)?.get(0);
        if !initialize || objects != 0 {
            return Err(Error::Schema);
        }
        client.batch_execute(layout.sql).map_err(pg_error)?;
        client
            .execute(
                "INSERT INTO htlk_metadata VALUES(1,$1,$2,$3)",
                &[
                    &layout.application,
                    &layout.version,
                    &htlk_executable::digest::hash_bytes(layout.sql.as_bytes()).to_string(),
                ],
            )
            .map_err(pg_error)?;
    }
    Ok(())
}

fn check_layout(client: &Client, layout: &Layout) -> store_db::Result<()> {
    let metadata = client
            .query_one(
                "SELECT left(application,64),version,left(layout_digest,128),octet_length(application),octet_length(layout_digest) FROM htlk_metadata WHERE singleton=1",
                &[],
            )
            .map_err(|_| Error::Schema)?;
    check_identity(&metadata, layout)?;
    if metadata.try_get::<_, i32>(3).map_err(|_| Error::Schema)? != layout.application.len() as i32
        || metadata.try_get::<_, i32>(4).map_err(|_| Error::Schema)? != 71
    {
        return Err(Error::Schema);
    }
    Ok(())
}

fn check_identity(metadata: &postgres::Row, layout: &Layout) -> store_db::Result<()> {
    if metadata
        .try_get::<_, String>(0)
        .map_err(|_| Error::Schema)?
        != layout.application
        || metadata.try_get::<_, i64>(1).map_err(|_| Error::Schema)? != layout.version
        || metadata
            .try_get::<_, String>(2)
            .map_err(|_| Error::Schema)?
            != htlk_executable::digest::hash_bytes(layout.sql.as_bytes()).to_string()
    {
        return Err(Error::Schema);
    }
    Ok(())
}
