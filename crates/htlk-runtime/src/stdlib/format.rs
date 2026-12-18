//! Syntax predicates. No DNS or network checks.
use super::support::*;
use base64::{
    Engine as _,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
library!("htlk.format","format.rs",
    is_email(string) -> boolean = |a,_,m| boolean(email_address::EmailAddress::is_valid(text(a,0,m)?));
    is_uuid(string) -> boolean = |a,_,m| boolean(uuid(text(a,0,m)?,None));
    is_uuid_v4(string) -> boolean = |a,_,m| boolean(uuid(text(a,0,m)?,Some(b'4')));
    is_uuid_v7(string) -> boolean = |a,_,m| boolean(uuid(text(a,0,m)?,Some(b'7')));
    is_ulid(string) -> boolean = |a,_,m| {
        let s=text(a,0,m)?;
        boolean(s.len()==26&&s.as_bytes()[0]<=b'7'&&s.bytes().all(|b|b"0123456789ABCDEFGHJKMNPQRSTVWXYZ".contains(&b.to_ascii_uppercase())))
    };
    is_identifier(string) -> boolean = |a,_,m| boolean(text(a,0,m)?.parse::<htlk_executable::Identifier>().is_ok());
    is_type_identifier(string) -> boolean = |a,_,m| {
        let s=text(a,0,m)?;
        boolean(s.as_bytes().first().is_some_and(u8::is_ascii_uppercase)&&s.bytes().all(|b|b.is_ascii_alphanumeric()))
    };
    is_slug(string) -> boolean = |a,_,m| boolean(text(a,0,m)?.split('-').all(|part| !part.is_empty()&&part.bytes().all(|b|b.is_ascii_lowercase()||b.is_ascii_digit())));
    is_hex(string) -> boolean = |a,_,m| boolean(hex(text(a,0,m)?));
    is_base64(string) -> boolean = |a,_,m| boolean(STANDARD.decode(text(a,0,m)?).is_ok());
    is_base64url(string) -> boolean = |a,_,m| boolean(URL_SAFE_NO_PAD.decode(text(a,0,m)?).is_ok());
    is_sha256(string) -> boolean = |a,_,m| {let s=text(a,0,m)?;boolean(s.len()==64&&hex(s))};
    is_htlk_digest(string) -> boolean = |a,_,m| boolean(text(a,0,m)?.parse::<htlk_executable::digest::Digest>().is_ok());
    is_integer(string) -> boolean = |a,_,m| boolean(text(a,0,m)?.parse::<i64>().is_ok());
    is_decimal(string) -> boolean = |a,_,m| boolean(text(a,0,m)?.parse::<f64>().is_ok_and(f64::is_finite));
    is_boolean(string) -> boolean = |a,_,m| boolean(matches!(text(a,0,m)?,"true"|"false"));
    is_e164(string) -> boolean = |a,_,m| boolean(text(a,0,m)?.strip_prefix('+').is_some_and(|n|(1..=15).contains(&n.len())&&!n.starts_with('0')&&n.bytes().all(|b|b.is_ascii_digit())));
    is_currency_code(string) -> boolean = |a,_,m| boolean(iso_currency::Currency::from_code(text(a,0,m)?).is_some());
    is_country_code(string) -> boolean = |a,_,m| boolean(isocountry::CountryCode::for_alpha2(text(a,0,m)?).is_ok());
    is_language_tag(string) -> boolean = |a,_,m| boolean(language_tags::LanguageTag::parse(text(a,0,m)?).is_ok());
    is_media_type(string) -> boolean = |a,_,m| boolean(text(a,0,m)?.parse::<mime::Mime>().is_ok());
    is_json_pointer(string) -> boolean = |a,_,m| match htlk_executable::JsonPointer::new(text(a,0,m)?,m.codec_limits()){
        Ok(_)=>boolean(true), Err(htlk_executable::JsonPointerError::InvalidSyntax{..})=>boolean(false),Err(e)=>Err(e.into())
    };
    is_semver(string) -> boolean = |a,_,m| boolean(semver::Version::parse(text(a,0,m)?).is_ok());
);

fn hex(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn uuid(s: &str, version: Option<u8>) -> bool {
    s.len() == 36
        && s.bytes().enumerate().all(|(i, b)| {
            if matches!(i, 8 | 13 | 18 | 23) {
                b == b'-'
            } else {
                b.is_ascii_hexdigit()
            }
        })
        && version.is_none_or(|v| {
            s.as_bytes()[14] == v
                && matches!(s.as_bytes()[19], b'8' | b'9' | b'a' | b'b' | b'A' | b'B')
        })
}
