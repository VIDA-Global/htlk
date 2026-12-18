use std::cmp::Ordering;

use cbor2::core::{Decoder as HeaderDecoder, Header};

use super::accounting::{add, check};
use super::error::CanonicalityReason;
use super::{Error, ErrorKind, FiniteFloat, LimitKind, Limits, Map, Value};

/// Decodes exactly one canonical HTLK CBOR value under fresh resource limits.
///
/// Noncanonical representations are rejected, never repaired. Byte strings are
/// opaque: a nested executable payload requires a separate explicit decode.
/// The complete input, including map keys and headers, counts toward the byte limit.
///
/// # Errors
/// Returns a structured error for invalid configuration, malformed, unsupported,
/// or noncanonical input, exhausted limits, or failed memory reservation.
/// Input errors carry a zero-based byte offset; truncation points to the input
/// length (the first missing byte). Configuration errors have no input offset.
/// No partially constructed value is returned.
///
/// # Examples
/// ```
/// use htlk_executable::cbor::{decode, Limits, Value};
/// assert_eq!(decode(&[0x18, 0x18], &Limits::default())?, Value::Integer(24));
/// # Ok::<(), htlk_executable::cbor::Error>(())
/// ```
pub fn decode(bytes: &[u8], limits: &Limits) -> Result<Value, Error> {
    limits.validate()?;
    check(
        bytes.len(),
        limits.max_document_bytes,
        LimitKind::DocumentBytes,
    )
    .map_err(|error| error.at(0))?;
    let mut decoder = Decoder {
        input: bytes,
        position: 0,
        limits,
    };
    let value = decoder.value(0)?;
    if decoder.position != bytes.len() {
        return Err(Error::new(ErrorKind::TrailingData).at(decoder.position));
    }
    Ok(value)
}

struct Decoder<'a> {
    input: &'a [u8],
    position: usize,
    limits: &'a Limits,
}

impl<'a> Decoder<'a> {
    fn value(&mut self, depth: usize) -> Result<Value, Error> {
        let start = self.position;
        self.value_inner(depth).map_err(|error| error.at(start))
    }

    fn value_inner(&mut self, depth: usize) -> Result<Value, Error> {
        check(depth, self.limits.max_depth, LimitKind::Depth)?;
        let initial = self.take(1)?[0];
        let major = initial >> 5;
        let additional = initial & 31;
        if major == 7 {
            return self.simple(additional);
        }
        if major == 6 {
            return Err(Error::new(ErrorKind::UnsupportedType));
        }
        let argument = self.argument(additional)?;
        self.definite(major, argument, depth)
    }

    fn definite(&mut self, major: u8, argument: u64, depth: usize) -> Result<Value, Error> {
        match major {
            0 | 1 => i64::try_from(argument)
                .map(|n| {
                    Value::Integer(if major == 0 {
                        n
                    } else {
                        !n
                    })
                })
                .map_err(|_| Error::new(ErrorKind::IntegerOutOfRange)),
            2 => self.byte_string(argument),
            3 => self.text(argument).and_then(own_text).map(Value::Text),
            4 => self.array(argument, depth),
            5 => self.map(argument, depth),
            _ => unreachable!("major type is three bits; tags and simple values handled above"),
        }
    }

    fn byte_string(&mut self, argument: u64) -> Result<Value, Error> {
        let bytes = self.payload(argument)?;
        let mut owned = Vec::new();
        owned.try_reserve_exact(bytes.len()).map_err(allocation)?;
        owned.extend_from_slice(bytes);
        Ok(Value::Bytes(owned))
    }

    fn take(&mut self, count: usize) -> Result<&'a [u8], Error> {
        // Subtraction is safe: position only advances through this method.
        if count > self.input.len() - self.position {
            return Err(Error::new(ErrorKind::UnexpectedEnd).at(self.input.len()));
        }
        let start = self.position;
        self.position += count;
        Ok(&self.input[start..self.position])
    }

    fn argument(&mut self, additional: u8) -> Result<u64, Error> {
        let (width, minimum) = match additional {
            0..=23 => return Ok(u64::from(additional)),
            24 => (1, 24),
            25 => (2, 0x100),
            26 => (4, 0x1_0000),
            27 => (8, 0x1_0000_0000),
            31 => return Err(Error::noncanonical(CanonicalityReason::IndefiniteLength)),
            _ => return Err(Error::new(ErrorKind::UnsupportedType)),
        };
        // Decode the shared argument as an unsigned header. This preserves u64
        // length diagnostics even on targets whose usize is narrower than u64.
        let mut bytes = [0; 9];
        bytes[0] = additional;
        bytes[1..1 + width].copy_from_slice(self.take(width)?);
        let Header::Positive(argument) = HeaderDecoder::from(&bytes[..1 + width])
            .pull()
            .expect("complete unsigned header")
        else {
            unreachable!("unsigned header prefix")
        };
        if argument < minimum {
            return Err(Error::noncanonical(CanonicalityReason::NonminimalHeader));
        }
        Ok(argument)
    }

    fn payload(&mut self, argument: u64) -> Result<&'a [u8], Error> {
        let len = length(
            argument,
            LimitKind::DocumentBytes,
            self.limits.max_document_bytes,
        )?;
        add(
            self.position,
            len,
            self.limits.max_document_bytes,
            LimitKind::DocumentBytes,
        )?;
        self.take(len)
    }

    fn text(&mut self, argument: u64) -> Result<&'a str, Error> {
        let payload_start = self.position;
        let bytes = self.payload(argument)?;
        std::str::from_utf8(bytes).map_err(|error| {
            Error::new(ErrorKind::InvalidUtf8).at(payload_start + error.valid_up_to())
        })
    }

    fn children(&self, argument: u64, depth: usize, map: bool) -> Result<(usize, usize), Error> {
        let len = length(
            argument,
            LimitKind::DocumentBytes,
            self.limits.max_document_bytes,
        )?;
        // Every child needs at least one byte; a map pair needs at least two.
        // Check the minimum required bytes before allocation or descent.
        let children = if map {
            add(
                len,
                len,
                self.limits.max_document_bytes,
                LimitKind::DocumentBytes,
            )?
        } else {
            len
        };
        add(
            self.position,
            children,
            self.limits.max_document_bytes,
            LimitKind::DocumentBytes,
        )?;
        if children > self.input.len() - self.position {
            return Err(Error::new(ErrorKind::UnexpectedEnd).at(self.input.len()));
        }
        let child_depth = if len == 0 {
            depth
        } else {
            add(depth, 1, self.limits.max_depth, LimitKind::Depth)?
        };
        Ok((len, child_depth))
    }

    fn array(&mut self, argument: u64, depth: usize) -> Result<Value, Error> {
        let (len, child_depth) = self.children(argument, depth, false)?;
        let mut values = Vec::new();
        for _ in 0..len {
            let value = self.value(child_depth)?;
            push(&mut values, value, len)?;
        }
        Ok(Value::Array(values))
    }

    fn map(&mut self, argument: u64, depth: usize) -> Result<Value, Error> {
        let (len, child_depth) = self.children(argument, depth, true)?;
        let mut entries = Vec::new();
        let mut previous: Option<&[u8]> = None;
        for _ in 0..len {
            let key_start = self.position;
            let key = self.key(child_depth).map_err(|error| error.at(key_start))?;
            let encoded_key = &self.input[key_start..self.position];
            if let Some(previous) = previous {
                key_order(previous, encoded_key).map_err(|error| error.at(key_start))?;
            }
            previous = Some(encoded_key);
            // Validate order before allocating an owned key. The input slice
            // remains borrowed while its associated value is decoded.
            let value = self.value(child_depth)?;
            let owned_key = own_text(key).map_err(|error| error.at(key_start))?;
            push(&mut entries, (owned_key, value), len)?;
        }
        Ok(Value::Map(Map::from_canonical_entries(entries)))
    }

    fn key(&mut self, depth: usize) -> Result<&'a str, Error> {
        check(depth, self.limits.max_depth, LimitKind::Depth)?;
        let initial = self.take(1)?[0];
        if initial >> 5 != 3 {
            return Err(Error::new(ErrorKind::UnsupportedType));
        }
        let argument = self.argument(initial & 31)?;
        self.text(argument)
    }

    fn simple(&mut self, additional: u8) -> Result<Value, Error> {
        match additional {
            20 => Ok(Value::Bool(false)),
            21 => Ok(Value::Bool(true)),
            22 => Ok(Value::Null),
            24 => {
                let simple = self.take(1)?[0];
                Err(if (20..=22).contains(&simple) {
                    Error::noncanonical(CanonicalityReason::WideSimple)
                } else {
                    Error::new(ErrorKind::UnsupportedType)
                })
            },
            25..=27 => self.float(additional),
            _ => Err(Error::new(ErrorKind::UnsupportedType)),
        }
    }

    fn float(&mut self, additional: u8) -> Result<Value, Error> {
        let start = self.position - 1;
        let mut decoder = HeaderDecoder::from(&self.input[start..]);
        let Header::Float(value) = decoder
            .pull()
            .map_err(|_| Error::new(ErrorKind::UnexpectedEnd).at(self.input.len()))?
        else {
            unreachable!("float prefix")
        };
        self.position = start + decoder.offset();
        let finite = FiniteFloat::new(value)?;
        if value == 0.0 && value.is_sign_negative() {
            return Err(Error::noncanonical(CanonicalityReason::NegativeZero));
        }
        if additional > 25 && cbor2::core::f64_to_f16(value).is_some() {
            return Err(Error::noncanonical(CanonicalityReason::WideFloat));
        }
        if additional == 27 && cbor2::core::f64_to_f32(value).is_some() {
            return Err(Error::noncanonical(CanonicalityReason::WideFloat));
        }
        Ok(Value::Float(finite))
    }
}

fn key_order(previous: &[u8], current: &[u8]) -> Result<(), Error> {
    match previous.cmp(current) {
        Ordering::Less => Ok(()),
        Ordering::Equal => Err(Error::new(ErrorKind::DuplicateMapKey)),
        Ordering::Greater => Err(Error::new(ErrorKind::MapKeyOutOfOrder)),
    }
}

fn length(argument: u64, limit: LimitKind, maximum: usize) -> Result<usize, Error> {
    let len = usize::try_from(argument)
        .map_err(|_| Error::new(ErrorKind::LimitExceeded { limit, maximum }))?;
    check(len, maximum, limit)?;
    Ok(len)
}

fn allocation(_: std::collections::TryReserveError) -> Error {
    Error::new(ErrorKind::AllocationFailed)
}

fn own_text(text: &str) -> Result<String, Error> {
    let mut owned = String::new();
    owned.try_reserve_exact(text.len()).map_err(allocation)?;
    owned.push_str(text);
    Ok(owned)
}

/// Grow only for completed children, never reserve an advertised collection in
/// full. Requested capacity is at most twice visited entries, capped by length.
fn push<T>(values: &mut Vec<T>, value: T, maximum: usize) -> Result<(), Error> {
    if values.len() == values.capacity() {
        let needed = values
            .len()
            .checked_add(1)
            .ok_or_else(|| Error::new(ErrorKind::AllocationFailed))?;
        let target = needed.max(values.capacity().saturating_mul(2).min(maximum));
        values
            .try_reserve_exact(target - values.len())
            .map_err(allocation)?;
    }
    values.push(value);
    Ok(())
}
