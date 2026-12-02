//! Encode and decode the raw wire frames that carry a PDU's bytes.
//! The frames include the length of a PDU as well as an identifier
//! that informs us how to decode it.  The length, ident and serial
//! number are encoded using a variable length integer encoding.
use anyhow::Context as _;
use smol::io::AsyncWriteExt;
use smol::prelude::*;
use thiserror::Error;

#[derive(Error, Debug)]
#[error("Corrupt Response: {0}")]
pub struct CorruptResponse(String);

/// Returns the encoded length of the leb128 representation of value
pub(crate) fn encoded_length(value: u64) -> usize {
    struct NullWrite {}
    impl std::io::Write for NullWrite {
        fn write(&mut self, buf: &[u8]) -> std::result::Result<usize, std::io::Error> {
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::result::Result<(), std::io::Error> {
            Ok(())
        }
    }

    leb128::write::unsigned(&mut NullWrite {}, value).unwrap()
}

pub(crate) const COMPRESSED_MASK: u64 = 1 << 63;

/// Upper bound on the payload size we are willing to allocate for a single PDU.
///
/// PDUs are framed with a leb128 length that is taken directly from the peer
/// over the network/pipe. A corrupt, truncated or malicious frame can declare
/// an arbitrarily large length, which previously led to an unbounded
/// `vec![0u8; data_len]` and an OOM-abort of the whole process. Rejecting
/// anything above this size turns that into a clean error instead.
pub(crate) const MAX_PDU_SIZE: usize = 256 * 1024 * 1024;

/// The length of the data of a frame, from the length the peer declared.
///
/// It is worked out in `u64` and checked against `MAX_PDU_SIZE` before it
/// becomes a `usize`: where `usize` is 32 bits wide, a declared length of
/// 2^32 + 5 would otherwise turn into 5 and pass for a small frame.
fn data_len_of(len: u64, ident: u64, serial: u64) -> Result<usize, String> {
    let header = (encoded_length(ident) + encoded_length(serial)) as u64;
    let data_len = len.checked_sub(header).ok_or_else(|| {
        format!(
            "sizes don't make sense: len:{len} serial:{serial} (enc={}) ident:{ident} (enc={})",
            encoded_length(serial),
            encoded_length(ident)
        )
    })?;
    match usize::try_from(data_len) {
        Ok(data_len) if data_len <= MAX_PDU_SIZE => Ok(data_len),
        _ => Err(format!(
            "PDU data length {data_len} exceeds the maximum of {MAX_PDU_SIZE} bytes"
        )),
    }
}

pub(crate) fn encode_raw_as_vec(
    ident: u64,
    serial: u64,
    data: &[u8],
    is_compressed: bool,
) -> anyhow::Result<Vec<u8>> {
    let len = data.len() + encoded_length(ident) + encoded_length(serial);
    let masked_len = if is_compressed {
        (len as u64) | COMPRESSED_MASK
    } else {
        len as u64
    };

    // Double-buffer the data; since we run with nodelay enabled, it is
    // desirable for the write to be a single packet (or at least, for
    // the header portion to go out in a single packet)
    let mut buffer = Vec::with_capacity(len + encoded_length(masked_len));

    leb128::write::unsigned(&mut buffer, masked_len).context("writing pdu len")?;
    leb128::write::unsigned(&mut buffer, serial).context("writing pdu serial")?;
    leb128::write::unsigned(&mut buffer, ident).context("writing pdu ident")?;
    buffer.extend_from_slice(data);

    if is_compressed {
        metrics::histogram!("pdu.encode.compressed.size").record(buffer.len() as f64);
    } else {
        metrics::histogram!("pdu.encode.size").record(buffer.len() as f64);
    }

    Ok(buffer)
}

/// Encode a frame.  If the data is compressed, the high bit of the length
/// is set to indicate that.  The data written out has the format:
/// tagged_len: leb128  (u64 msb is set if data is compressed)
/// serial: leb128
/// ident: leb128
/// data bytes
pub(crate) fn encode_raw<W: std::io::Write>(
    ident: u64,
    serial: u64,
    data: &[u8],
    is_compressed: bool,
    mut w: W,
) -> anyhow::Result<usize> {
    let buffer = encode_raw_as_vec(ident, serial, data, is_compressed)?;
    w.write_all(&buffer).context("writing pdu data buffer")?;
    Ok(buffer.len())
}

pub(crate) async fn encode_raw_async<W: Unpin + AsyncWriteExt>(
    ident: u64,
    serial: u64,
    data: &[u8],
    is_compressed: bool,
    w: &mut W,
) -> anyhow::Result<usize> {
    let buffer = encode_raw_as_vec(ident, serial, data, is_compressed)?;
    w.write_all(&buffer)
        .await
        .context("writing pdu data buffer")?;
    Ok(buffer.len())
}

/// Read a single leb128 encoded value from the stream
pub(crate) async fn read_u64_async<R>(r: &mut R) -> anyhow::Result<u64>
where
    R: Unpin + AsyncRead + std::fmt::Debug,
{
    let mut buf = vec![];
    loop {
        let mut byte = [0u8];
        let nread = r.read(&mut byte).await?;
        if nread == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "EOF while reading leb128 encoded value",
            )
            .into());
        }
        buf.push(byte[0]);

        match leb128::read::unsigned(&mut buf.as_slice()) {
            Ok(n) => {
                return Ok(n);
            }
            Err(leb128::read::Error::IoError(_)) => continue,
            Err(leb128::read::Error::Overflow) => anyhow::bail!("leb128 is too large"),
        }
    }
}

/// Read a single leb128 encoded value from the stream
pub(crate) fn read_u64<R: std::io::Read>(mut r: R) -> anyhow::Result<u64> {
    leb128::read::unsigned(&mut r)
        .map_err(|err| match err {
            leb128::read::Error::IoError(ioerr) => anyhow::Error::new(ioerr),
            err => anyhow::Error::new(err),
        })
        .context("reading leb128")
}

#[derive(Debug)]
pub(crate) struct Decoded {
    pub(crate) ident: u64,
    pub(crate) serial: u64,
    pub(crate) data: Vec<u8>,
    pub(crate) is_compressed: bool,
}

/// Decode a frame.
/// See encode_raw() for the frame format.
pub(crate) async fn decode_raw_async<R: Unpin + AsyncRead + std::fmt::Debug>(
    r: &mut R,
    max_serial: Option<u64>,
) -> anyhow::Result<Decoded> {
    let len = read_u64_async(r)
        .await
        .context("decode_raw_async failed to read PDU length")?;
    let (len, is_compressed) = if (len & COMPRESSED_MASK) != 0 {
        (len & !COMPRESSED_MASK, true)
    } else {
        (len, false)
    };
    let serial = read_u64_async(r)
        .await
        .context("decode_raw_async failed to read PDU serial")?;
    if let Some(max_serial) = max_serial {
        if serial > max_serial && max_serial > 0 {
            return Err(CorruptResponse(format!(
                "decode_raw_async: serial {serial} is implausibly large \
                (bigger than {max_serial})"
            ))
            .into());
        }
    }
    let ident = read_u64_async(r)
        .await
        .context("decode_raw_async failed to read PDU ident")?;
    let data_len = data_len_of(len, ident, serial)
        .map_err(|why| CorruptResponse(format!("decode_raw_async: {why}")))?;

    if is_compressed {
        metrics::histogram!("pdu.decode.compressed.size").record(data_len as f64);
    } else {
        metrics::histogram!("pdu.decode.size").record(data_len as f64);
    }

    let mut data = vec![0u8; data_len];
    r.read_exact(&mut data).await.with_context(|| {
        format!(
            "decode_raw_async failed to read {} bytes of data \
            for PDU of length {} with serial={} ident={}",
            data_len, len, serial, ident
        )
    })?;
    Ok(Decoded {
        ident,
        serial,
        data,
        is_compressed,
    })
}

/// Decode a frame.
/// See encode_raw() for the frame format.
pub(crate) fn decode_raw<R: std::io::Read>(mut r: R) -> anyhow::Result<Decoded> {
    let len = read_u64(r.by_ref()).context("reading PDU length")?;
    let (len, is_compressed) = if (len & COMPRESSED_MASK) != 0 {
        (len & !COMPRESSED_MASK, true)
    } else {
        (len, false)
    };
    let serial = read_u64(r.by_ref()).context("reading PDU serial")?;
    let ident = read_u64(r.by_ref()).context("reading PDU ident")?;
    let data_len =
        data_len_of(len, ident, serial).map_err(|why| anyhow::anyhow!("decode_raw: {why}"))?;

    if is_compressed {
        metrics::histogram!("pdu.decode.compressed.size").record(data_len as f64);
    } else {
        metrics::histogram!("pdu.decode.size").record(data_len as f64);
    }

    let mut data = vec![0u8; data_len];
    r.read_exact(&mut data).with_context(|| {
        format!(
            "reading {} bytes of data for PDU of length {} with serial={} ident={}",
            data_len, len, serial, ident
        )
    })?;
    Ok(Decoded {
        ident,
        serial,
        data,
        is_compressed,
    })
}

pub(crate) fn serialize<T: serde::Serialize>(t: &T) -> Result<(Vec<u8>, bool), anyhow::Error> {
    // Measured on a real unix-domain-socket round trip (the mux protocol's
    // actual transport): compressing every PDU with flate2 costs more wall
    // time than it saves, even after fixing a one-shot-vs-streaming
    // inefficiency in the compressor call (~1.55x slower end to end for a
    // realistic large GetLinesResponse, despite shrinking the payload by
    // ~47x) -- for this protocol, always sending the raw bytes wins.
    // `deserialize` below still understands compressed data, so an older
    // peer that did compress is still readable.
    let mut uncompressed = Vec::new();
    let mut encode = varbincode::Serializer::new(&mut uncompressed);
    t.serialize(&mut encode)?;
    Ok((uncompressed, false))
}

pub(crate) fn deserialize<T: serde::de::DeserializeOwned, R: std::io::Read>(
    mut r: R,
    is_compressed: bool,
) -> Result<T, anyhow::Error> {
    if is_compressed {
        let mut decompress = flate2::read::ZlibDecoder::new(r);
        let mut decode = varbincode::Deserializer::new(&mut decompress);
        serde::Deserialize::deserialize(&mut decode).map_err(Into::into)
    } else {
        let mut decode = varbincode::Deserializer::new(&mut r);
        serde::Deserialize::deserialize(&mut decode).map_err(Into::into)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEADER: u64 = 2;

    #[test]
    fn a_length_above_u32_max_is_too_large_not_truncated() {
        // Cut to 32 bits, each of these is a small length (5, 0, MAX_PDU_SIZE).
        for len in [
            (1u64 << 32) + 5 + HEADER,
            (1u64 << 32) + HEADER,
            (1u64 << 32) + MAX_PDU_SIZE as u64 + HEADER,
            u64::from(u32::MAX) + 1 + HEADER,
            !COMPRESSED_MASK,
        ] {
            let why = data_len_of(len, 1, 0).unwrap_err();
            assert!(why.contains("exceeds the maximum"), "{len}: {why}");
        }
    }

    #[test]
    fn a_length_smaller_than_its_header_is_refused() {
        for len in [0, 1, HEADER - 1] {
            let why = data_len_of(len, 1, 0).unwrap_err();
            assert!(why.contains("sizes don't make sense"), "{len}: {why}");
        }
    }

    #[test]
    fn the_limit_itself_is_allowed_and_one_more_is_not() {
        let max = MAX_PDU_SIZE as u64;
        assert_eq!(data_len_of(max + HEADER, 1, 0), Ok(MAX_PDU_SIZE));
        assert!(data_len_of(max + HEADER + 1, 1, 0).is_err());
        assert_eq!(data_len_of(HEADER, 1, 0), Ok(0));
    }

    #[test]
    fn the_header_is_as_long_as_the_numbers_in_it_are() {
        // 300 takes two bytes in leb128, so the header is three bytes here.
        assert_eq!(data_len_of(10, 300, 0), Ok(7));
        assert_eq!(data_len_of(10, 300, 300), Ok(6));
    }

    #[test]
    fn both_decoders_refuse_a_length_above_u32_max_before_reading_data() {
        let mut frame = Vec::new();
        leb128::write::unsigned(&mut frame, (1u64 << 32) + 5 + HEADER).unwrap();
        leb128::write::unsigned(&mut frame, 0).unwrap();
        leb128::write::unsigned(&mut frame, 1).unwrap();

        let err = decode_raw(frame.as_slice()).unwrap_err().to_string();
        assert!(err.contains("exceeds the maximum"), "{err}");

        let mut cursor = smol::io::Cursor::new(frame);
        let err = smol::block_on(decode_raw_async(&mut cursor, None))
            .unwrap_err()
            .to_string();
        assert!(err.contains("exceeds the maximum"), "{err}");
    }
}
