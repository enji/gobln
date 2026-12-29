//! Zero-dependency minimal MessagePack codec for Gobln `web-fullstack` RPC.
//!
//! Supports `nil`, `bool`, `int`/`uint`, `float32`/`float64`, `str`, `bin`, and `array`
//! with minimal-length encoding and strict bounds/UTF-8 validation on decode.

use std::fmt;

use crate::rpc::RpcResponse;

/// MIME content type for MessagePack RPC payloads.
pub const MSGPACK_CONTENT_TYPE: &str = "application/msgpack";

/// Maximum nested array depth accepted by [`decode`] to guard against stack overflow.
const MAX_DECODE_DEPTH: usize = 256;

/// Supported MessagePack wire values for Gobln RPC.
#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Nil,
    Bool(bool),
    Int(i64),
    UInt(u64),
    Float32(f32),
    Float64(f64),
    Str(String),
    Bin(Vec<u8>),
    Array(Vec<Value>),
}

/// Errors returned by [`decode`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CodecError {
    UnexpectedEof,
    TrailingBytes(usize),
    InvalidUtf8,
    UnsupportedFormat(u8),
    LengthOverflow,
}

impl fmt::Display for CodecError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnexpectedEof => write!(f, "unexpected end of MessagePack input"),
            Self::TrailingBytes(n) => write!(f, "unexpected {n} trailing byte(s) after value"),
            Self::InvalidUtf8 => write!(f, "invalid UTF-8 sequence in MessagePack string"),
            Self::UnsupportedFormat(b) => write!(f, "unsupported MessagePack format byte 0x{b:02x}"),
            Self::LengthOverflow => write!(f, "MessagePack length or nesting limit exceeded"),
        }
    }
}

impl std::error::Error for CodecError {}

/// Encodes `value` into a newly allocated MessagePack byte vector.
pub fn encode(value: &Value) -> Vec<u8> {
    let mut out = Vec::new();
    encode_into(value, &mut out);
    out
}

/// Appends the minimal-length MessagePack encoding of `value` onto `out`.
pub fn encode_into(value: &Value, out: &mut Vec<u8>) {
    match value {
        Value::Nil => out.push(0xc0),
        Value::Bool(false) => out.push(0xc2),
        Value::Bool(true) => out.push(0xc3),
        Value::Int(v) => encode_int(*v, out),
        Value::UInt(v) => encode_uint(*v, out),
        Value::Float32(v) => {
            out.push(0xca);
            out.extend_from_slice(&v.to_be_bytes());
        }
        Value::Float64(v) => {
            out.push(0xcb);
            out.extend_from_slice(&v.to_be_bytes());
        }
        Value::Str(s) => encode_str(s.as_bytes(), out),
        Value::Bin(b) => encode_bin(b, out),
        Value::Array(items) => {
            encode_array_len(items.len(), out);
            for item in items {
                encode_into(item, out);
            }
        }
    }
}

/// Wraps an encoded [`Value`] in an [`RpcResponse`] with [`MSGPACK_CONTENT_TYPE`].
pub fn rpc_msgpack_response(value: &Value) -> RpcResponse {
    RpcResponse {
        content_type: MSGPACK_CONTENT_TYPE,
        body: encode(value),
    }
}

fn encode_uint(v: u64, out: &mut Vec<u8>) {
    if v <= 0x7f {
        out.push(v as u8);
    } else if v <= u8::MAX as u64 {
        out.push(0xcc);
        out.push(v as u8);
    } else if v <= u16::MAX as u64 {
        out.push(0xcd);
        out.extend_from_slice(&(v as u16).to_be_bytes());
    } else if v <= u32::MAX as u64 {
        out.push(0xce);
        out.extend_from_slice(&(v as u32).to_be_bytes());
    } else {
        out.push(0xcf);
        out.extend_from_slice(&v.to_be_bytes());
    }
}

fn encode_int(v: i64, out: &mut Vec<u8>) {
    if v >= 0 {
        encode_uint(v as u64, out);
    } else if v >= -32 {
        out.push((v as i8) as u8);
    } else if v >= i8::MIN as i64 {
        out.push(0xd0);
        out.push((v as i8) as u8);
    } else if v >= i16::MIN as i64 {
        out.push(0xd1);
        out.extend_from_slice(&(v as i16).to_be_bytes());
    } else if v >= i32::MIN as i64 {
        out.push(0xd2);
        out.extend_from_slice(&(v as i32).to_be_bytes());
    } else {
        out.push(0xd3);
        out.extend_from_slice(&v.to_be_bytes());
    }
}

fn encode_str(bytes: &[u8], out: &mut Vec<u8>) {
    let len = bytes.len();
    if len <= 31 {
        out.push(0xa0 | (len as u8));
    } else if len <= u8::MAX as usize {
        out.push(0xd9);
        out.push(len as u8);
    } else if len <= u16::MAX as usize {
        out.push(0xda);
        out.extend_from_slice(&(len as u16).to_be_bytes());
    } else {
        let len32 = u32::try_from(len).expect("MessagePack string exceeds u32::MAX bytes");
        out.push(0xdb);
        out.extend_from_slice(&len32.to_be_bytes());
    }
    out.extend_from_slice(bytes);
}

fn encode_bin(bytes: &[u8], out: &mut Vec<u8>) {
    let len = bytes.len();
    if len <= u8::MAX as usize {
        out.push(0xc4);
        out.push(len as u8);
    } else if len <= u16::MAX as usize {
        out.push(0xc5);
        out.extend_from_slice(&(len as u16).to_be_bytes());
    } else {
        let len32 = u32::try_from(len).expect("MessagePack binary exceeds u32::MAX bytes");
        out.push(0xc6);
        out.extend_from_slice(&len32.to_be_bytes());
    }
    out.extend_from_slice(bytes);
}

fn encode_array_len(len: usize, out: &mut Vec<u8>) {
    if len <= 15 {
        out.push(0x90 | (len as u8));
    } else if len <= u16::MAX as usize {
        out.push(0xdc);
        out.extend_from_slice(&(len as u16).to_be_bytes());
    } else {
        let len32 = u32::try_from(len).expect("MessagePack array exceeds u32::MAX elements");
        out.push(0xdd);
        out.extend_from_slice(&len32.to_be_bytes());
    }
}

struct Cursor<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Cursor<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, pos: 0 }
    }

    fn remaining(&self) -> usize {
        self.bytes.len().saturating_sub(self.pos)
    }

    fn read_u8(&mut self) -> Result<u8, CodecError> {
        let b = *self.bytes.get(self.pos).ok_or(CodecError::UnexpectedEof)?;
        self.pos += 1;
        Ok(b)
    }

    fn read_exact_slice(&mut self, len: usize) -> Result<&'a [u8], CodecError> {
        if self.remaining() < len {
            return Err(CodecError::UnexpectedEof);
        }
        let end = self.pos + len;
        let slice = &self.bytes[self.pos..end];
        self.pos = end;
        Ok(slice)
    }

    fn read_u16(&mut self) -> Result<u16, CodecError> {
        let s = self.read_exact_slice(2)?;
        Ok(u16::from_be_bytes([s[0], s[1]]))
    }

    fn read_u32(&mut self) -> Result<u32, CodecError> {
        let s = self.read_exact_slice(4)?;
        Ok(u32::from_be_bytes([s[0], s[1], s[2], s[3]]))
    }

    fn read_u64(&mut self) -> Result<u64, CodecError> {
        let s = self.read_exact_slice(8)?;
        Ok(u64::from_be_bytes([
            s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7],
        ]))
    }

    fn read_len_u32(&mut self) -> Result<usize, CodecError> {
        let raw = self.read_u32()?;
        usize::try_from(raw).map_err(|_| CodecError::LengthOverflow)
    }
}

/// Decodes a single MessagePack value from `bytes`, rejecting any trailing bytes.
pub fn decode(bytes: &[u8]) -> Result<Value, CodecError> {
    let mut cur = Cursor::new(bytes);
    let value = decode_value(&mut cur, 0)?;
    if cur.remaining() != 0 {
        return Err(CodecError::TrailingBytes(cur.remaining()));
    }
    Ok(value)
}

fn decode_value(cur: &mut Cursor<'_>, depth: usize) -> Result<Value, CodecError> {
    if depth > MAX_DECODE_DEPTH {
        return Err(CodecError::LengthOverflow);
    }
    let tag = cur.read_u8()?;
    match tag {
        // positive fixint
        0x00..=0x7f => Ok(Value::Int(tag as i64)),
        // fixarray
        0x90..=0x9f => decode_array(cur, (tag & 0x0f) as usize, depth),
        // fixstr
        0xa0..=0xbf => decode_str(cur, (tag & 0x1f) as usize),
        // nil
        0xc0 => Ok(Value::Nil),
        // bool
        0xc2 => Ok(Value::Bool(false)),
        0xc3 => Ok(Value::Bool(true)),
        // bin8 / bin16 / bin32
        0xc4 => {
            let len = cur.read_u8()? as usize;
            Ok(Value::Bin(cur.read_exact_slice(len)?.to_vec()))
        }
        0xc5 => {
            let len = cur.read_u16()? as usize;
            Ok(Value::Bin(cur.read_exact_slice(len)?.to_vec()))
        }
        0xc6 => {
            let len = cur.read_len_u32()?;
            Ok(Value::Bin(cur.read_exact_slice(len)?.to_vec()))
        }
        // float32 / float64
        0xca => {
            let s = cur.read_exact_slice(4)?;
            Ok(Value::Float32(f32::from_be_bytes([s[0], s[1], s[2], s[3]])))
        }
        0xcb => {
            let s = cur.read_exact_slice(8)?;
            Ok(Value::Float64(f64::from_be_bytes([
                s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7],
            ])))
        }
        // uint8 / uint16 / uint32 / uint64
        0xcc => Ok(Value::UInt(cur.read_u8()? as u64)),
        0xcd => Ok(Value::UInt(cur.read_u16()? as u64)),
        0xce => Ok(Value::UInt(cur.read_u32()? as u64)),
        0xcf => Ok(Value::UInt(cur.read_u64()?)),
        // int8 / int16 / int32 / int64
        0xd0 => Ok(Value::Int(cur.read_u8()? as i8 as i64)),
        0xd1 => Ok(Value::Int(cur.read_u16()? as i16 as i64)),
        0xd2 => Ok(Value::Int(cur.read_u32()? as i32 as i64)),
        0xd3 => Ok(Value::Int(cur.read_u64()? as i64)),
        // str8 / str16 / str32
        0xd9 => {
            let len = cur.read_u8()? as usize;
            decode_str(cur, len)
        }
        0xda => {
            let len = cur.read_u16()? as usize;
            decode_str(cur, len)
        }
        0xdb => {
            let len = cur.read_len_u32()?;
            decode_str(cur, len)
        }
        // array16 / array32
        0xdc => {
            let len = cur.read_u16()? as usize;
            decode_array(cur, len, depth)
        }
        0xdd => {
            let len = cur.read_len_u32()?;
            decode_array(cur, len, depth)
        }
        // negative fixint
        0xe0..=0xff => Ok(Value::Int(tag as i8 as i64)),
        other => Err(CodecError::UnsupportedFormat(other)),
    }
}

fn decode_str(cur: &mut Cursor<'_>, len: usize) -> Result<Value, CodecError> {
    let slice = cur.read_exact_slice(len)?;
    let s = std::str::from_utf8(slice).map_err(|_| CodecError::InvalidUtf8)?;
    Ok(Value::Str(s.to_string()))
}

fn decode_array(cur: &mut Cursor<'_>, len: usize, depth: usize) -> Result<Value, CodecError> {
    // Every MessagePack item occupies at least 1 byte, preventing OOM on forged headers.
    if len > cur.remaining() {
        return Err(CodecError::UnexpectedEof);
    }
    let mut items = Vec::with_capacity(len);
    for _ in 0..len {
        items.push(decode_value(cur, depth + 1)?);
    }
    Ok(Value::Array(items))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_all_supported_types_and_boundaries() {
        let cases = vec![
            Value::Nil,
            Value::Bool(false),
            Value::Bool(true),
            Value::Int(0),
            Value::Int(127),
            Value::UInt(128),
            Value::UInt(255),
            Value::UInt(65535),
            Value::UInt(u64::MAX),
            Value::Int(-1),
            Value::Int(-32),
            Value::Int(-33),
            Value::Int(i64::MIN),
            Value::Float32(3.5),
            Value::Float64(-123.456_789),
            Value::Str(String::new()),
            Value::Str("hello".to_string()),
            Value::Str("a".repeat(40)),
            Value::Str("こんにちは🦀".to_string()),
            Value::Bin(Vec::new()),
            Value::Bin((0u8..=255).chain(0u8..=40).collect()),
            Value::Array(Vec::new()),
            Value::Array(vec![
                Value::Nil,
                Value::Array(vec![Value::Bool(true), Value::Int(-7)]),
                Value::Str("nested".to_string()),
            ]),
            Value::Array((0..20).map(Value::Int).collect()),
        ];

        for val in cases {
            let encoded = encode(&val);
            let decoded = decode(&encoded).unwrap_or_else(|e| panic!("decode failed for {val:?}: {e}"));
            assert_eq!(decoded, val);
        }
    }

    #[test]
    fn encodes_minimal_length_representations() {
        assert_eq!(encode(&Value::Nil), vec![0xc0]);
        assert_eq!(encode(&Value::Bool(false)), vec![0xc2]);
        assert_eq!(encode(&Value::Bool(true)), vec![0xc3]);
        assert_eq!(encode(&Value::Int(42)), vec![0x2a]);
        assert_eq!(encode(&Value::Int(-1)), vec![0xff]);
        assert_eq!(encode(&Value::Int(-32)), vec![0xe0]);
        assert_eq!(encode(&Value::Int(-33)), vec![0xd0, 0xdf]);
        assert_eq!(encode(&Value::UInt(128)), vec![0xcc, 0x80]);
        assert_eq!(encode(&Value::Array(vec![])), vec![0x90]);
        assert_eq!(encode(&Value::Str("hi".to_string())), vec![0xa2, b'h', b'i']);
    }

    #[test]
    fn rejects_malformed_inputs_safely() {
        assert_eq!(decode(&[]), Err(CodecError::UnexpectedEof));
        assert_eq!(decode(&[0xcc]), Err(CodecError::UnexpectedEof));
        assert_eq!(decode(&[0xa3, b'a', b'b']), Err(CodecError::UnexpectedEof));
        assert_eq!(decode(&[0xdd, 0xff, 0xff, 0xff, 0xff]), Err(CodecError::UnexpectedEof));
        assert_eq!(decode(&[0xc0, 0x00]), Err(CodecError::TrailingBytes(1)));
        assert_eq!(decode(&[0xa2, 0xff, 0xfe]), Err(CodecError::InvalidUtf8));
        assert_eq!(decode(&[0x80]), Err(CodecError::UnsupportedFormat(0x80)));
    }

    #[test]
    fn encodes_gobln_rpc_wire_conventions() {
        // 0-arg and 1-arg requests
        assert_eq!(decode(&encode(&Value::Array(vec![]))).unwrap(), Value::Array(vec![]));
        assert_eq!(
            decode(&encode(&Value::Array(vec![Value::Int(41)]))).unwrap(),
            Value::Array(vec![Value::Int(41)])
        );

        // Named tuple positionally: (count: 1, ok: true) -> [1, true]
        let tuple = Value::Array(vec![Value::Int(1), Value::Bool(true)]);
        assert_eq!(decode(&encode(&tuple)).unwrap(), tuple);

        // Enum with 0-based tag: Idle -> [0], Pair(42, "ok") -> [2, 42, "ok"]
        let idle = Value::Array(vec![Value::Int(0)]);
        let pair = Value::Array(vec![Value::Int(2), Value::Int(42), Value::Str("ok".to_string())]);
        assert_eq!(decode(&encode(&idle)).unwrap(), idle);
        assert_eq!(decode(&encode(&pair)).unwrap(), pair);

        // Option[T]: None -> Nil, Some(None) -> [Nil], Some(Some(1)) -> [[1]]
        assert_eq!(decode(&encode(&Value::Nil)).unwrap(), Value::Nil);
        let some_none = Value::Array(vec![Value::Nil]);
        let some_some_1 = Value::Array(vec![Value::Array(vec![Value::Int(1)])]);
        assert_eq!(decode(&encode(&some_none)).unwrap(), some_none);
        assert_eq!(decode(&encode(&some_some_1)).unwrap(), some_some_1);

        // Result[T, RpcError]: Ok(42) -> [0, 42], Err(BadRequest("missing id")) -> [1, [1, "missing id"]]
        let ok = Value::Array(vec![Value::Int(0), Value::Int(42)]);
        let err = Value::Array(vec![
            Value::Int(1),
            Value::Array(vec![Value::Int(1), Value::Str("missing id".to_string())]),
        ]);
        assert_eq!(decode(&encode(&ok)).unwrap(), ok);
        assert_eq!(decode(&encode(&err)).unwrap(), err);

        // Vec[u8] encoded as Bin (0xc4...), not Array (0x90..0x9f)
        let bin_bytes = encode(&Value::Bin(vec![1, 2, 3]));
        assert_eq!(bin_bytes, vec![0xc4, 3, 1, 2, 3]);
    }
}
