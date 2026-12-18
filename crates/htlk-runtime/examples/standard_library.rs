//! Print exact manifests, category declarations or the signature reference.
use htlk_executable::{
    BuiltinType, FunctionSignature, JsonDocument, Library, Port, ValueType, ValueTypeKind as K,
    cbor::{Limits, Value},
};
use htlk_runtime::{StandardLibrary as Category, StandardLibraryCatalog, StandardLibrarySelection};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

fn main() -> Result<()> {
    let limits = Limits::default();
    let catalog = StandardLibraryCatalog::discover(StandardLibrarySelection::All, &limits)?;
    let args = std::env::args().skip(1).collect::<Vec<_>>();
    match args.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        ["list"] => for (category, manifest) in catalog.iter() {
            println!("{}\t{}\t{}\t{}", category.id(), category.alias(), manifest.version(), manifest.functions().len());
        },
        ["declare", "--all"] => println!("function_library std = functions.standard() {{\n    version = \"1\"\n    digest = \"{}\"\n}}", catalog.bundle_digest().ok_or("incomplete bundle")?),
        ["manifest", "--all"] => {
            let values = catalog.iter().map(|(_,l)|l.to_value(&limits)).collect::<std::result::Result<Vec<_>,_>>()?;
            print_manifest(&Value::Array(values), &limits)?;
        }
        ["declare", id] => {
            let (category, library) = lookup(&catalog,id)?;
            println!("function_library {} = functions.library(\"{}\") {{\n    version = \"{}\"\n    digest = \"{}\"\n}}",category.alias(),category.id(),library.version(),library.implementation_digest());
        }
        ["manifest", id] => print_manifest(&lookup(&catalog,id)?.1.to_value(&limits)?, &limits)?,
        ["describe", name] => {
            let (id, key) = name.rsplit_once('.').ok_or("expected htlk.category.function")?;
            let (category, library)=lookup(&catalog,id)?;
            let function = library.function(key).ok_or("unknown function")?;
            println!("{name}{} [{}]",signature(function),class(category,key,function));
        }
        ["reference"] => reference(&catalog),
        _ => return Err("usage: standard_library list | declare ID|--all | manifest ID|--all | describe ID.FUNCTION | reference".into()),
    }
    Ok(())
}

fn lookup<'a>(catalog: &'a StandardLibraryCatalog, id: &str) -> Result<(Category, &'a Library)> {
    catalog
        .iter()
        .find(|(category, _)| category.id() == id)
        .ok_or_else(|| "unknown library ID".into())
}

fn print_manifest(value: &Value, limits: &Limits) -> Result<()> {
    let doc = JsonDocument::from_value(value, limits)?;
    println!("{}", std::str::from_utf8(doc.as_bytes())?);
    Ok(())
}

fn class(category: Category, name: &str, sig: &FunctionSignature) -> &'static str {
    if category == Category::Convert || category == Category::Encoding && name != "is_utf8" {
        return "conversion";
    }
    if matches!(
        sig.returns().value_type().kind(),
        K::Builtin(BuiltinType::Boolean)
    ) {
        return "predicate";
    }
    if category == Category::Stats
        || name.ends_with("_count")
        || name.starts_with("count")
        || matches!(
            name,
            "cardinality"
                | "success_ratio"
                | "jaccard_similarity"
                | "size"
                | "depth"
                | "byte_length"
        )
    {
        return "aggregation";
    }
    if matches!(
        name,
        "parse_json"
            | "try_parse"
            | "checked"
            | "stringify"
            | "to_unix_ms"
            | "from_unix_ms"
            | "parse_ms"
            | "format_ms"
            | "from_list"
            | "to_list"
    ) {
        return "conversion";
    }
    if !sig.returns().required()
        || matches!(
            category,
            Category::Error | Category::McpValidation | Category::Type | Category::Version
        )
        || matches!(
            name,
            "keys"
                | "values"
                | "entries"
                | "text_blocks"
                | "content_kinds"
                | "validation"
                | "candidates"
                | "resource_uris"
                | "media_types"
                | "scheme"
                | "path"
                | "basename"
                | "dirname"
                | "stem"
                | "components"
                | "placeholders"
                | "missing_arguments"
                | "extra_arguments"
                | "algorithm"
                | "hex"
                | "type_of"
                | "year"
                | "month"
                | "day"
                | "hour"
                | "minute"
                | "second"
                | "day_of_week"
        )
    {
        return "accessor";
    }
    "transformation"
}

fn signature(sig: &FunctionSignature) -> String {
    format!(
        "({}) -> {}",
        parameters(sig.parameters()),
        port(sig.returns())
    )
}

fn parameters(ports: &[Port]) -> String {
    ports.iter().map(port).collect::<Vec<_>>().join(", ")
}

fn port(p: &Port) -> String {
    let value = ty(p.value_type());
    if p.required() {
        value
    } else {
        format!("optional({value})")
    }
}

fn ty(t: &ValueType) -> String {
    match t.kind() {
        K::Builtin(b) => b.as_str().into(),
        K::List(child) => format!("list({})", ty(child)),
        K::Map(child) => format!("map({})", ty(child)),
        K::Var(id) => id.as_str().to_ascii_uppercase(),
        K::Function {
            parameters: inputs,
            returns,
        } => format!("fn({}) -> {}", parameters(inputs), port(returns)),
        K::Record(fields) => format!(
            "record {{ {} }}",
            fields
                .iter()
                .map(|(name, p)| format!("{name} = {}", port(p)))
                .collect::<Vec<_>>()
                .join(", ")
        ),
        K::Enum(values) => format!("enum({})", values.join(", ")),
        K::Union(types) => format!(
            "union({})",
            types.iter().map(ty).collect::<Vec<_>>().join(", ")
        ),
        K::Schema(id) => format!("schema({id})"),
    }
}

fn reference(catalog: &StandardLibraryCatalog) {
    println!(
        "# Standard function signatures\n\nSee the [function library guide](function-library.md) for linking, examples and evaluation rules. `T` and `U` are type parameters. `fn` requires a static callback. All names below assume the bundle alias `std`."
    );
    for (category, library) in catalog.iter() {
        println!(
            "\n## {} (version {})\n\n| Function | Signature | Class |\n|---|---|---|",
            category.id(),
            library.version()
        );
        for (name, sig) in library.functions() {
            println!(
                "| `std.{}.{}` | `{}` | {} |",
                category.alias(),
                name.as_str(),
                signature(sig),
                class(category, name.as_str(), sig)
            );
        }
    }
}
