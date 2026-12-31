#![doc = include_str!("README.md")]
#![forbid(unsafe_code)]

mod accounting;
mod decode;
mod encode;
mod error;
mod limits;
mod value;

pub use decode::decode;
pub use encode::{encode, encoded_len};
pub use error::{Error, ErrorKind, LimitKind};
pub use limits::Limits;
pub use value::{FiniteFloat, Map, Value};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn measured_length_matches_canonical_wire_vectors_across_integer_widths() {
        let limits = Limits::default();
        for bytes in [
            &[0x17][..],
            &[0x18, 0x18],
            &[0x39, 0x01, 0x00],
            &[0x82, 0x19, 0xff, 0xff, 0x1a, 0x00, 0x01, 0x00, 0x00],
        ] {
            let value = decode(bytes, &limits).unwrap();
            assert_eq!(encoded_len(&value, &limits).unwrap(), bytes.len());
            assert_eq!(encode(&value, &limits).unwrap(), bytes);
        }
    }
}
