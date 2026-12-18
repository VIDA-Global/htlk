use super::support::*;
use sha2::{Digest as _, Sha512};
use std::fmt::Write;
library!("htlk.digest","digest.rs",
    sha256(bytes) -> string = |a,_,m| string(sha256(bytes(a,0,m)?));
    sha512(bytes) -> string = |a,_,m| string(sha512(bytes(a,0,m)?));
    sha256_text(string) -> string = |a,_,m| string(sha256(text(a,0,m)?.as_bytes()));
    sha256_json(json) -> string = |a,_,m| {
        let x=value(a,0)?;
        m.inspect(x)?;
        let doc=htlk_executable::JsonDocument::from_value(x,m.codec_limits())?;
        m.charge(doc.as_bytes().len() as u64)?;
        string(sha256(doc.as_bytes()))
    };
    matches_sha256(bytes,string) -> boolean = |a,_,m| boolean(sha256(bytes(a,0,m)?)==text(a,1,m)?);
    matches_sha512(bytes,string) -> boolean = |a,_,m| boolean(sha512(bytes(a,0,m)?)==text(a,1,m)?);
    is_valid(string) -> boolean = |a,_,m| boolean(parts(text(a,0,m)?).is_ok());
    algorithm(string) -> string = |a,_,m| string(parts(text(a,0,m)?)?.0);
    hex(string) -> string = |a,_,m| string(parts(text(a,0,m)?)?.1);
);

fn sha256(bs: &[u8]) -> String {
    htlk_executable::digest::hash_bytes(bs).to_string()
}

fn sha512(bs: &[u8]) -> String {
    let mut out = String::from("sha512:");
    for byte in Sha512::digest(bs) {
        write!(out, "{byte:02x}").expect("writing to String");
    }
    out
}

fn parts(s: &str) -> Result<(&str, &str), E> {
    let (algorithm, hex) = s.split_once(':').ok_or(E::OperandType)?;
    if matches!((algorithm, hex.len()), ("sha256", 64) | ("sha512", 128))
        && hex
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    {
        Ok((algorithm, hex))
    } else {
        Err(E::OperandType)
    }
}
