use super::accounting::{add, check};
use super::{Error, ErrorKind, LimitKind, Limits, Map, Value};
use cbor2::core::{Encoder as HeaderEncoder, Header, simple};

/// Encodes exactly one value using the HTLK deterministic CBOR profile.
///
/// Maps use canonical key order, floats use the shortest exact width, and
/// integers remain distinct from floats. All headers and map keys count toward
/// the byte budget. No partial output is returned on failure.
///
/// # Errors
/// Returns [`ErrorKind::InvalidLimits`] for unsupported configuration,
/// [`ErrorKind::LimitExceeded`] for an exhausted ceiling, or
/// [`ErrorKind::AllocationFailed`] if output storage cannot be reserved.
///
/// # Examples
/// ```
/// use htlk_executable::cbor::{encode, Limits, Value};
/// assert_eq!(encode(&Value::Integer(24), &Limits::default())?, [0x18, 0x18]);
/// # Ok::<(), htlk_executable::cbor::Error>(())
/// ```
pub fn encode(value: &Value, limits: &Limits) -> Result<Vec<u8>, Error> {
    limits.validate()?;
    let mut encoder = Encoder::<true> {
        output: Vec::new(),
        size: 0,
        limits,
    };
    encoder.value(value, 0)?;
    Ok(encoder.output)
}

/// Counts exactly the bytes that the canonical encoder would emit. Uses the
/// same header, depth, key and width rules without allocating output.
///
/// # Errors
/// Returns the same configuration and limit errors as [`encode`].
pub fn encoded_len(value: &Value, limits: &Limits) -> Result<usize, Error> {
    limits.validate()?;
    let mut encoder = Encoder::<false> {
        output: Vec::new(),
        size: 0,
        limits,
    };
    encoder.value(value, 0)?;
    Ok(encoder.size)
}

struct Encoder<'a, const EMIT: bool> {
    output: Vec<u8>,
    size: usize,
    limits: &'a Limits,
}

impl<const EMIT: bool> Encoder<'_, EMIT> {
    fn value(&mut self, value: &Value, depth: usize) -> Result<(), Error> {
        check(depth, self.limits.max_depth, LimitKind::Depth)?;
        match value {
            Value::Null => self.scalar(Header::Simple(simple::NULL)),
            Value::Bool(value) => self.boolean(*value),
            Value::Integer(value) => self.integer(*value),
            Value::Float(value) => self.scalar(Header::Float(f64::from(*value))),
            Value::Text(value) => self.string(value.as_bytes(), true),
            Value::Bytes(value) => self.string(value, false),
            Value::Array(values) => self.array(values, depth),
            Value::Map(values) => self.map(values, depth),
        }
    }

    fn boolean(&mut self, value: bool) -> Result<(), Error> {
        self.scalar(Header::Simple(if value {
            simple::TRUE
        } else {
            simple::FALSE
        }))
    }

    fn integer(&mut self, value: i64) -> Result<(), Error> {
        // Complementing gives -1 - value without overflowing at i64::MIN.
        self.scalar(if value < 0 {
            Header::Negative(!(value as u64))
        } else {
            Header::Positive(value as u64)
        })
    }

    fn array(&mut self, values: &[Value], depth: usize) -> Result<(), Error> {
        let child_depth = self.child_depth(depth, !values.is_empty())?;
        self.header(4, values.len() as u64)?;
        for value in values {
            self.value(value, child_depth)?;
        }
        Ok(())
    }

    fn map(&mut self, values: &Map, depth: usize) -> Result<(), Error> {
        let child_depth = self.child_depth(depth, !values.is_empty())?;
        self.header(5, values.len() as u64)?;
        for (key, value) in values.iter() {
            self.string(key.as_bytes(), true)?;
            self.value(value, child_depth)?;
        }
        Ok(())
    }

    fn child_depth(&self, depth: usize, has_children: bool) -> Result<usize, Error> {
        if has_children {
            // Checked before the next recursive call, not after entering it.
            add(depth, 1, self.limits.max_depth, LimitKind::Depth)
        } else {
            Ok(depth)
        }
    }

    fn header(&mut self, major: u8, argument: u64) -> Result<(), Error> {
        let (bytes, len) = header(major, argument);
        self.append(&[&bytes[..len]])
    }

    fn string(&mut self, bytes: &[u8], text: bool) -> Result<(), Error> {
        let (header, len) = header(
            if text {
                3
            } else {
                2
            },
            bytes.len() as u64,
        );
        // Account for header plus full payload before allocating either.
        self.append(&[&header[..len], bytes])
    }

    fn scalar(&mut self, value: Header) -> Result<(), Error> {
        let (bytes, len) = encode_header(value);
        self.append(&[&bytes[..len]])
    }

    fn append(&mut self, parts: &[&[u8]]) -> Result<(), Error> {
        let maximum = self.limits.max_document_bytes;
        let mut needed = self.size;
        for part in parts {
            needed = add(needed, part.len(), maximum, LimitKind::DocumentBytes)?;
        }
        if !EMIT {
            self.size = needed;
            return Ok(());
        }
        if needed > self.output.capacity() {
            // Amortized growth, with every requested capacity bounded by the
            // document ceiling. The allocator may supply more than requested.
            let target = needed.max(self.output.capacity().saturating_mul(2).min(maximum));
            self.output
                .try_reserve_exact(target - self.output.len())
                .map_err(|_| Error::new(ErrorKind::AllocationFailed))?;
        }
        for part in parts {
            self.output.extend_from_slice(part);
        }
        self.size = needed;
        Ok(())
    }
}

/// Shortest header, using fixed stack scratch even for the largest argument.
fn header(major: u8, argument: u64) -> ([u8; 9], usize) {
    let (mut bytes, len) = encode_header(Header::Positive(argument));
    // All definite-length headers share the unsigned argument encoding.
    bytes[0] |= major << 5;
    (bytes, len)
}

/// The pinned backend chooses the same preferred widths as its Serde path.
/// Only headers enter the backend; bodies and allocations remain HTLK-owned.
fn encode_header(header: Header) -> ([u8; 9], usize) {
    let mut bytes = [0; 9];
    let mut remaining = bytes.as_mut_slice();
    HeaderEncoder::from(&mut remaining)
        .push(header)
        .expect("HTLK scalar and length headers fit nine bytes");
    let len = 9 - remaining.len();
    (bytes, len)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn largest_length_headers_need_no_large_allocation() {
        for major in 2..=5 {
            for (argument, expected) in [
                (0xffff_ffff, vec![major << 5 | 26, 0xff, 0xff, 0xff, 0xff]),
                (0x1_0000_0000, vec![major << 5 | 27, 0, 0, 0, 1, 0, 0, 0, 0]),
            ] {
                let (bytes, len) = header(major, argument);
                assert_eq!(&bytes[..len], expected);
            }
            let (bytes, len) = header(major, u64::MAX);
            assert_eq!(len, 9);
            assert_eq!(bytes[0], major << 5 | 27);
            assert_eq!(&bytes[1..], &[0xff; 8]);
        }
    }

    #[test]
    fn failed_document_reservation_leaves_output_unallocated() {
        let limits = Limits {
            max_document_bytes: 2,
            ..Limits::default()
        };
        let mut encoder = Encoder::<true> {
            output: Vec::new(),
            size: 0,
            limits: &limits,
        };
        assert!(encoder.string(b"abc", true).is_err());
        assert_eq!(encoder.output.capacity(), 0);
    }

    #[test]
    fn count_matches_real_encoding_at_size_and_depth_boundaries() {
        let value = Value::Map(
            Map::try_from_entries(vec![(
                "π".into(),
                Value::Array(vec![
                    Value::Text("x".repeat(24)),
                    Value::Bytes(vec![1; 256]),
                    Value::Integer(i64::MIN),
                    Value::Float(crate::cbor::FiniteFloat::new(1.5).unwrap()),
                    Value::Bool(true),
                    Value::Null,
                ]),
            )])
            .unwrap(),
        );
        let n = encode(&value, &Limits::default()).unwrap().len();
        for max_depth in [1, 2, 3] {
            for max_document_bytes in [n - 1, n, n + 1] {
                let limits = Limits {
                    max_document_bytes,
                    max_depth,
                };
                assert_eq!(
                    encoded_len(&value, &limits),
                    encode(&value, &limits).map(|b| b.len())
                );
            }
        }
    }
}
