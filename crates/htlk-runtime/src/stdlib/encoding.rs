use super::support::*;
use base64::{
    Engine as _,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use htlk_executable::JsonDocument;
library!("htlk.encoding","encoding.rs",
    base64_encode(bytes) -> string = |a,_,m| encode(a,m,false);
    base64url_encode(bytes) -> string = |a,_,m| encode(a,m,true);
    base64_decode(string) -> bytes = |a,_,m| binary(STANDARD.decode(text(a,0,m)?).map_err(|_|E::OperandType)?);
    base64url_decode(string) -> bytes = |a,_,m| binary(URL_SAFE_NO_PAD.decode(text(a,0,m)?).map_err(|_|E::OperandType)?);
    hex_encode(bytes) -> string = |a,_,m| {
        let input=bytes(a,0,m)?;
        let n=input.len().saturating_mul(2);
        bounded(n,m)?;
        let mut out=String::with_capacity(n);
        for &b in input {
            for digit in [b>>4,b&15]{out.push(char::from(b"0123456789abcdef"[usize::from(digit)]));}
        }
        string(out)
    };
    hex_decode(string) -> bytes = |a,_,m| {
        let input=text(a,0,m)?;
        if !input.len().is_multiple_of(2)||!input.bytes().all(|b|b.is_ascii_hexdigit()){return Err(E::OperandType)}
        let values=(0..input.len()).step_by(2).map(|i|u8::from_str_radix(&input[i..i+2],16).map_err(|_|E::OperandType)).collect::<Result<Vec<_>,_>>()?;
        binary(values)
    };
    utf8_encode(string) -> bytes = |a,_,m| binary(text(a,0,m)?.as_bytes().to_vec());
    utf8_decode(bytes) -> string = |a,_,m| string(std::str::from_utf8(bytes(a,0,m)?).map_err(|_|E::OperandType)?);
    is_utf8(bytes) -> boolean = |a,_,m| boolean(std::str::from_utf8(bytes(a,0,m)?).is_ok());
    url_encode(string) -> string = |a,_,m| percent_encode(text(a,0,m)?,m);
    url_decode(string) -> string = |a,_,m| string(percent_decode(text(a,0,m)?)?);
    json_escape(string) -> string = |a,_,m| {
        m.inspect(value(a,0)?)?;
        let doc=JsonDocument::from_value(value(a,0)?,m.codec_limits())?;
        let s=std::str::from_utf8(doc.as_bytes()).map_err(|_|E::OperandType)?;
        string(&s[1..s.len()-1])
    };
    json_unescape(string) -> string = |a,_,m| {
        let s=text(a,0,m)?;
        bounded(s.len()+2,m)?;
        let doc=JsonDocument::new(format!("\"{s}\"").as_bytes(),m.codec_limits())?;
        string(as_text(doc.value())?)
    };
);

fn binary(bs: Vec<u8>) -> Output {
    Ok(V::Present(Value::Bytes(bs)))
}

fn encode(a: &[Arg], m: &mut Meter<'_>, url: bool) -> Output {
    let bs = bytes(a, 0, m)?;
    bounded(
        base64::encoded_len(bs.len(), !url).ok_or(E::Limit("base64"))?,
        m,
    )?;
    string(if url {
        URL_SAFE_NO_PAD.encode(bs)
    } else {
        STANDARD.encode(bs)
    })
}
