//! Native HDIFFSF20 single-stream decoder with compio positional I/O.
//! The TaskPool owns source verification, staging and atomic output commit;
//! this module only materializes a temporary candidate.
use std::io::{self, ErrorKind};
use std::path::Path;

use compio::io::{AsyncReadAt, AsyncWriteAtExt};
use zstd::stream::raw::{Decoder as ZstdDecoder, Operation};

mod checkpoint;
pub use checkpoint::HdiffCheckpoint;

const IO_CHUNK: usize = 256 * 1024;
const MAX_STEP_MEMORY: usize = 64 * 1024 * 1024;

fn bad(message: &'static str) -> io::Error {
    io::Error::new(ErrorKind::InvalidData, message)
}

fn packed_uint(bytes: &mut &[u8], tag_bits: u8) -> io::Result<u64> {
    let Some((&first, rest)) = bytes.split_first() else {
        return Err(bad("truncated packed integer"));
    };
    let continuation_bit = 1u8 << (7 - tag_bits);
    let mut value = u64::from(first & (continuation_bit - 1));
    let mut remaining = rest;
    if first & continuation_bit != 0 {
        loop {
            let Some((&byte, rest)) = remaining.split_first() else {
                return Err(bad("truncated packed integer"));
            };
            if value > (u64::MAX >> 7) {
                return Err(bad("packed integer overflow"));
            }
            value = (value << 7) | u64::from(byte & 0x7f);
            remaining = rest;
            if byte & 0x80 == 0 {
                break;
            }
        }
    }
    *bytes = remaining;
    Ok(value)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Compression {
    None,
    Zstd,
}

struct Header {
    new_size: u64,
    old_size: u64,
    cover_count: u64,
    step_mem_size: usize,
    diff_size: u64,
    encoded_size: u64,
    is_compressed: bool,
    data_offset: u64,
}

impl Header {
    fn parse(prefix: &[u8], patch_size: u64) -> io::Result<Self> {
        let terminator = prefix
            .iter()
            .position(|&b| b == 0)
            .ok_or(bad("missing HDiff magic terminator"))?;
        let magic =
            std::str::from_utf8(&prefix[..terminator]).map_err(|_| bad("invalid HDiff magic"))?;
        let compression = match magic {
            "HDIFFSF20&" => Compression::None,
            "HDIFFSF20&zstd" => Compression::Zstd,
            _ => {
                return Err(io::Error::new(
                    ErrorKind::Unsupported,
                    format!("unsupported HDiff format or compression: {magic}"),
                ))
            }
        };
        let mut fields = &prefix[terminator + 1..];
        let new_size = packed_uint(&mut fields, 0)?;
        let old_size = packed_uint(&mut fields, 0)?;
        let cover_count = packed_uint(&mut fields, 0)?;
        let step_mem_size = usize::try_from(packed_uint(&mut fields, 0)?)
            .map_err(|_| bad("invalid step memory size"))?;
        let diff_size = packed_uint(&mut fields, 0)?;
        let compressed_size = packed_uint(&mut fields, 0)?;
        if step_mem_size == 0 || step_mem_size > MAX_STEP_MEMORY {
            return Err(bad("invalid HDiff step memory bound"));
        }
        if cover_count == 0 {
            return Err(bad("HDiff contains no covers"));
        }
        let consumed = prefix.len() - fields.len();
        let data_offset = consumed as u64;
        let encoded_size = if compressed_size == 0 {
            diff_size
        } else {
            compressed_size
        };
        if data_offset.checked_add(encoded_size) != Some(patch_size) {
            return Err(bad("HDiff payload length does not match patch file size"));
        }
        if compressed_size > 0 && compression == Compression::None {
            return Err(bad("compressed payload without declared codec"));
        }
        Ok(Self {
            new_size,
            old_size,
            cover_count,
            step_mem_size,
            diff_size,
            encoded_size,
            is_compressed: compressed_size > 0,
            data_offset,
        })
    }
}

/// Validate the canonical wire header before allowing install mutation.
pub(super) fn validate_input(path: &Path, old_size: u64, new_size: u64) -> io::Result<()> {
    use std::io::Read;
    let mut file = std::fs::File::open(path)?;
    let size = file.metadata()?.len();
    let mut prefix = vec![0; size.min(512) as usize];
    file.read_exact(&mut prefix)?;
    let header = Header::parse(&prefix, size)?;
    if header.old_size != old_size || header.new_size != new_size {
        return Err(bad(
            "HDiff header sizes differ from the selected patch plan",
        ));
    }
    Ok(())
}

/// HDiff cover positions are relative to the preceding cover's end, NOT the
/// current step's beginning. Resetting this state at a step boundary causes
/// the "cover oldPos underflow" failure with negative cross-step deltas.
#[derive(Default)]
struct Covers {
    old_pos: u64,
    new_pos: u64,
    length: u64,
}

struct Cover {
    old_pos: u64,
    new_pos: u64,
    new_gap_start: u64,
    length: u64,
}

impl Covers {
    fn next(&mut self, data: &mut &[u8]) -> io::Result<Cover> {
        let is_negative = data.first().ok_or(bad("missing cover"))? & 0x80 != 0;
        let old_end = self
            .old_pos
            .checked_add(self.length)
            .ok_or(bad("old cover end overflow"))?;
        let new_end = self
            .new_pos
            .checked_add(self.length)
            .ok_or(bad("new cover end overflow"))?;
        let delta = packed_uint(data, 1)?;
        let old_pos = if is_negative {
            old_end
                .checked_sub(delta)
                .ok_or(bad("cover oldPos underflow"))?
        } else {
            old_end
                .checked_add(delta)
                .ok_or(bad("cover oldPos overflow"))?
        };
        let new_pos = new_end
            .checked_add(packed_uint(data, 0)?)
            .ok_or(bad("cover newPos overflow"))?;
        let length = packed_uint(data, 0)?;
        self.old_pos = old_pos;
        self.new_pos = new_pos;
        self.length = length;
        Ok(Cover {
            old_pos,
            new_pos,
            new_gap_start: new_end,
            length,
        })
    }
}

struct Rle0 {
    offset: usize,
    zero_remaining: u64,
    value_remaining: u64,
    decode_zero: bool,
}

impl Rle0 {
    fn new(offset: usize) -> Self {
        Self {
            offset,
            zero_remaining: 0,
            value_remaining: 0,
            decode_zero: true,
        }
    }

    fn add(&mut self, step: &[u8], target: &mut [u8]) -> io::Result<()> {
        let mut codes = &step[self.offset..];
        let mut pos = 0;
        while pos < target.len() {
            if self.zero_remaining != 0 {
                let n = self.zero_remaining.min((target.len() - pos) as u64);
                self.zero_remaining -= n;
                pos += n as usize;
            } else if self.value_remaining != 0 {
                let n = self.value_remaining.min((target.len() - pos) as u64) as usize;
                if n > codes.len() {
                    return Err(bad("RLE value data exhausted"));
                }
                for (dst, source) in target[pos..pos + n].iter_mut().zip(&codes[..n]) {
                    *dst = dst.wrapping_add(*source);
                }
                codes = &codes[n..];
                self.value_remaining -= n as u64;
                pos += n;
            } else if self.decode_zero {
                self.decode_zero = false;
                self.zero_remaining = packed_uint(&mut codes, 0)?;
            } else {
                self.decode_zero = true;
                self.value_remaining = packed_uint(&mut codes, 0)?;
                if self.value_remaining > codes.len() as u64 {
                    return Err(bad("RLE value run exceeds step buffer"));
                }
            }
        }
        self.offset = step.len() - codes.len();
        Ok(())
    }
}

struct AsyncDiff {
    file_offset: u64,
    bytes_left: u64,
    expected: u64,
    delivered: u64,
    decoder: Option<ZstdDecoder<'static>>,
    encoded: Vec<u8>,
    encoded_pos: usize,
    decoded: Vec<u8>,
    decoded_pos: usize,
    frame_finished: bool,
}

impl AsyncDiff {
    fn new(header: &Header) -> io::Result<Self> {
        let mut decoder = if header.is_compressed {
            Some(ZstdDecoder::new()?)
        } else {
            None
        };
        if let Some(ref mut decoder) = decoder {
            decoder.set_parameter(zstd::zstd_safe::DParameter::WindowLogMax(27))?;
        }
        Ok(Self {
            file_offset: header.data_offset,
            bytes_left: header.encoded_size,
            expected: header.diff_size,
            delivered: 0,
            decoder,
            encoded: Vec::new(),
            encoded_pos: 0,
            decoded: Vec::new(),
            decoded_pos: 0,
            frame_finished: false,
        })
    }

    async fn refill_encoded(&mut self, input: &compio::fs::File) -> io::Result<bool> {
        if self.bytes_left == 0 {
            return Ok(false);
        }
        let request = self.bytes_left.min(IO_CHUNK as u64) as usize;
        let compio::BufResult(result, data) =
            input.read_at(vec![0; request], self.file_offset).await;
        let count = result?;
        if count == 0 {
            return Err(io::Error::new(
                ErrorKind::UnexpectedEof,
                "truncated HDiff input",
            ));
        }
        self.file_offset += count as u64;
        self.bytes_left -= count as u64;
        self.encoded = data[..count].to_vec();
        self.encoded_pos = 0;
        Ok(true)
    }

    async fn refill_decoded(&mut self, input: &compio::fs::File) -> io::Result<()> {
        if self.frame_finished {
            return Err(io::Error::new(
                ErrorKind::UnexpectedEof,
                "HDiff compressed frame ended before declared output",
            ));
        }
        self.decoded_pos = 0;
        self.decoded.clear();
        loop {
            if self.encoded_pos == self.encoded.len() && !self.refill_encoded(input).await? {
                return Err(io::Error::new(
                    ErrorKind::UnexpectedEof,
                    "HDiff decoded stream ended prematurely",
                ));
            }
            if let Some(ref mut decoder) = self.decoder {
                let mut dest = vec![0u8; IO_CHUNK];
                let status =
                    decoder.run_on_buffers(&self.encoded[self.encoded_pos..], &mut dest)?;
                self.encoded_pos += status.bytes_read;
                if status.remaining == 0 {
                    self.frame_finished = true;
                    if self.bytes_left != 0 || self.encoded_pos != self.encoded.len() {
                        return Err(bad("HDiff contains trailing compressed frame data"));
                    }
                }
                dest.truncate(status.bytes_written);
                if !dest.is_empty() {
                    self.decoded = dest;
                    return Ok(());
                }
                if status.bytes_read == 0 {
                    return Err(bad("compressed HDiff stream made no decoding progress"));
                }
            } else {
                self.decoded = self.encoded[self.encoded_pos..].to_vec();
                self.encoded_pos = self.encoded.len();
                return Ok(());
            }
        }
    }

    async fn exact(&mut self, input: &compio::fs::File, output: &mut [u8]) -> io::Result<()> {
        if (output.len() as u64) > self.expected.saturating_sub(self.delivered) {
            return Err(bad("HDiff decoded data exceeds declared size"));
        }
        let mut copied = 0;
        while copied < output.len() {
            if self.decoded_pos == self.decoded.len() {
                self.refill_decoded(input).await?;
            }
            let n = (output.len() - copied).min(self.decoded.len() - self.decoded_pos);
            output[copied..copied + n]
                .copy_from_slice(&self.decoded[self.decoded_pos..self.decoded_pos + n]);
            self.decoded_pos += n;
            copied += n;
        }
        self.delivered += output.len() as u64;
        Ok(())
    }

    async fn uint(&mut self, input: &compio::fs::File) -> io::Result<u64> {
        let mut first = [0u8; 1];
        self.exact(input, &mut first).await?;
        let mut value = u64::from(first[0] & 0x7f);
        if first[0] & 0x80 != 0 {
            loop {
                let mut next = [0u8; 1];
                self.exact(input, &mut next).await?;
                if value > (u64::MAX >> 7) {
                    return Err(bad("HDiff packed integer overflow"));
                }
                value = (value << 7) | u64::from(next[0] & 0x7f);
                if next[0] & 0x80 == 0 {
                    break;
                }
            }
        }
        Ok(value)
    }

    async fn finish(&mut self, input: &compio::fs::File) -> io::Result<()> {
        if self.delivered != self.expected || self.decoded_pos != self.decoded.len() {
            return Err(bad(
                "HDiff stream contains trailing or missing decoded bytes",
            ));
        }
        if self.decoder.is_none() {
            if self.bytes_left != 0 || self.encoded_pos != self.encoded.len() {
                return Err(bad("HDiff uncompressed stream has unread input"));
            }
            return Ok(());
        }
        // Reaching the advertised byte count is not enough: validate the
        // compressed frame trailer/checksum and reject additional frames.
        while !self.frame_finished {
            if self.encoded_pos == self.encoded.len() && !self.refill_encoded(input).await? {
                return Err(io::Error::new(
                    ErrorKind::UnexpectedEof,
                    "HDiff zstd frame trailer is truncated",
                ));
            }
            let mut probe = [0u8; 1];
            let status = self
                .decoder
                .as_mut()
                .expect("checked decoder")
                .run_on_buffers(&self.encoded[self.encoded_pos..], &mut probe)?;
            self.encoded_pos += status.bytes_read;
            if status.bytes_written != 0 {
                return Err(bad("HDiff decoded beyond declared size"));
            }
            if status.remaining == 0 {
                self.frame_finished = true;
            } else if status.bytes_read == 0 {
                return Err(bad("HDiff zstd frame could not finish"));
            }
        }
        if self.bytes_left != 0 || self.encoded_pos != self.encoded.len() {
            return Err(bad("HDiff contains trailing compressed frame data"));
        }
        Ok(())
    }
}

struct Step {
    buffer: Vec<u8>,
    expected_len: usize,
    cover_end: usize,
    cover_offset: usize,
    rle: Rle0,
}

struct Decoder {
    header: Header,
    diff: AsyncDiff,
    covers: Covers,
    remaining_covers: u64,
    written: u64,
    step: Option<Step>,
    cover: Option<Cover>,
}

impl Decoder {
    async fn start(base: &compio::fs::File, patch: &compio::fs::File) -> io::Result<Self> {
        let patch_size = patch.metadata().await?.len();
        let compio::BufResult(result, prefix) = patch.read_at(vec![0u8; 512], 0).await;
        let header = Header::parse(&prefix[..result?], patch_size)?;
        if base.metadata().await?.len() != header.old_size {
            return Err(bad("HDiff base file size differs from header"));
        }
        Ok(Self {
            diff: AsyncDiff::new(&header)?,
            covers: Covers::default(),
            remaining_covers: header.cover_count,
            header,
            written: 0,
            step: None,
            cover: None,
        })
    }

    async fn advance(
        &mut self,
        base: &compio::fs::File,
        patch: &compio::fs::File,
        output: &mut compio::fs::File,
        mut budget: usize,
    ) -> io::Result<bool> {
        while budget != 0 {
            if self.step.is_none() {
                if self.remaining_covers == 0 {
                    if self.written != self.header.new_size {
                        return Err(bad("HDiff output size differs from header"));
                    }
                    self.diff.finish(patch).await?;
                    return Ok(true);
                }
                let cover_end = usize::try_from(self.diff.uint(patch).await?)
                    .map_err(|_| bad("cover buffer too large"))?;
                let rle_len = usize::try_from(self.diff.uint(patch).await?)
                    .map_err(|_| bad("RLE buffer too large"))?;
                let total = cover_end
                    .checked_add(rle_len)
                    .ok_or(bad("step buffer overflow"))?;
                if cover_end == 0 || total > self.header.step_mem_size {
                    return Err(bad("invalid HDiff step buffer lengths"));
                }
                self.step = Some(Step {
                    buffer: Vec::with_capacity(total),
                    expected_len: total,
                    cover_end,
                    cover_offset: 0,
                    rle: Rle0::new(cover_end),
                });
            }
            let step = self.step.as_mut().unwrap();
            let filled = step.buffer.len();
            if filled < step.expected_len {
                let length = (step.expected_len - filled).min(budget).min(IO_CHUNK);
                step.buffer.resize(filled + length, 0);
                self.diff.exact(patch, &mut step.buffer[filled..]).await?;
                budget -= length;
                continue;
            }
            if self.cover.is_none() {
                if step.cover_offset == step.cover_end {
                    self.step = None;
                    continue;
                }
                if self.remaining_covers == 0 {
                    return Err(bad("too many HDiff covers"));
                }
                let mut remaining = &step.buffer[step.cover_offset..step.cover_end];
                let cover = self.covers.next(&mut remaining)?;
                step.cover_offset = step.cover_end - remaining.len();
                if cover.new_gap_start != self.written {
                    return Err(bad("HDiff covers overlap or skip output"));
                }
                if cover
                    .new_pos
                    .checked_add(cover.length)
                    .is_none_or(|end| end > self.header.new_size)
                {
                    return Err(bad("HDiff cover exceeds expected output"));
                }
                if cover
                    .old_pos
                    .checked_add(cover.length)
                    .is_none_or(|end| end > self.header.old_size)
                {
                    return Err(bad("HDiff cover exceeds base"));
                }
                self.remaining_covers -= 1;
                if cover.length == 0 && self.remaining_covers != 0 {
                    return Err(bad("zero-length non-final HDiff cover"));
                }
                self.cover = Some(cover);
                // Cover parsing also consumes a quantum when covers are tiny.
                budget = budget.saturating_sub(32);
                continue;
            }
            let cover = self.cover.as_ref().unwrap();
            let max_chunk = budget.min(IO_CHUNK) as u64;
            let bytes = if self.written < cover.new_pos {
                let length = (cover.new_pos - self.written).min(max_chunk) as usize;
                let mut bytes = vec![0; length];
                self.diff.exact(patch, &mut bytes).await?;
                bytes
            } else if self.written < cover.new_pos + cover.length {
                let offset = self.written - cover.new_pos;
                let length = (cover.length - offset).min(max_chunk) as usize;
                let compio::BufResult(result, mut bytes) =
                    base.read_at(vec![0; length], cover.old_pos + offset).await;
                let len = result?;
                if len == 0 {
                    return Err(io::Error::new(
                        ErrorKind::UnexpectedEof,
                        "HDiff base ended mid-cover",
                    ));
                }
                bytes.truncate(len);
                step.rle.add(&step.buffer, &mut bytes)?;
                bytes
            } else {
                self.cover = None;
                continue;
            };
            let written = bytes.len();
            let compio::BufResult(result, _) = output.write_all_at(bytes, self.written).await;
            result?;
            self.written += written as u64;
            budget -= written;
        }
        Ok(false)
    }
}

/// Create a new temporary candidate for the decoder tests.
#[cfg(test)]
async fn apply(base: &Path, patch: &Path, temporary: &Path) -> io::Result<()> {
    let base = compio::fs::File::open(base).await?;
    let patch = compio::fs::File::open(patch).await?;
    let mut decoder = Decoder::start(&base, &patch).await?;
    let mut output = compio::fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(temporary)
        .await?;
    decoder
        .advance(&base, &patch, &mut output, usize::MAX)
        .await?;
    output.sync_all().await?;
    output.close().await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn enc(mut n: u64) -> Vec<u8> {
        let mut result = vec![(n & 0x7f) as u8];
        n >>= 7;
        while n > 0 {
            result.push((n & 0x7f) as u8);
            n >>= 7;
        }
        result.reverse();
        let prefix_len = result.len().saturating_sub(1);
        for b in &mut result[..prefix_len] {
            *b |= 0x80;
        }
        result
    }

    fn cover(delta: u8, negative: bool, new_gap: u64, length: u64) -> Vec<u8> {
        assert!(delta < 64);
        let mut result = vec![delta | if negative { 0x80 } else { 0 }];
        result.extend(enc(new_gap));
        result.extend(enc(length));
        result
    }

    fn step(covers: &[u8], rle: &[u8], literals: &[u8], out: &mut Vec<u8>) {
        out.extend(enc(covers.len() as u64));
        out.extend(enc(rle.len() as u64));
        out.extend(covers);
        out.extend(rle);
        out.extend(literals);
    }

    fn patch_data(old_size: u64, new_size: u64, payload: &[u8], compressed: bool) -> Vec<u8> {
        let (encoding, encoded) = if compressed {
            ("zstd", zstd::bulk::compress(payload, 1).unwrap())
        } else {
            ("", payload.to_vec())
        };
        let mut bytes = format!("HDIFFSF20&{encoding}\0").into_bytes();
        for n in [
            new_size,
            old_size,
            2,
            4096,
            payload.len() as u64,
            if compressed { encoded.len() as u64 } else { 0 },
        ] {
            bytes.extend(enc(n));
        }
        bytes.extend(encoded);
        bytes
    }

    #[test]
    fn keeps_old_and_new_positions_across_steps() {
        let mut covers = Covers::default();
        let first = cover(2, false, 0, 4);
        let a = covers.next(&mut first.as_slice()).unwrap();
        assert_eq!((a.old_pos, a.new_pos, a.length), (2, 0, 4));
        let next = cover(3, true, 1, 3);
        let b = covers.next(&mut next.as_slice()).unwrap();
        assert_eq!((b.old_pos, b.new_pos, b.length), (3, 5, 3));
        let mut invalid = next.as_slice();
        assert!(Covers::default().next(&mut invalid).is_err());
    }

    #[compio::test]
    async fn patches_cross_step_negative_delta_uncompressed() {
        round_trip(false).await;
    }

    #[compio::test]
    async fn patches_cross_step_negative_delta_zstd() {
        round_trip(true).await;
    }

    async fn round_trip(compressed: bool) {
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path().join("base.bin");
        let patch = tmp.path().join("delta.patch");
        let output = tmp.path().join("new.bin");
        let original = b"0123456789abcdef";
        std::fs::write(&base, original).unwrap();
        let mut data = Vec::new();
        // Cover #1: base[2..6] => "2345".
        step(&cover(2, false, 0, 4), &enc(4), &[], &mut data);
        // Cover #2: base[3..6], with literal "X" before its new position.
        step(&cover(3, true, 1, 3), &enc(3), b"X", &mut data);
        std::fs::write(
            &patch,
            patch_data(original.len() as u64, 8, &data, compressed),
        )
        .unwrap();
        apply(&base, &patch, &output).await.unwrap();
        assert_eq!(std::fs::read(output).unwrap(), b"2345X345");
    }

    #[test]
    fn rle_values_wrap_and_signed_cover_positions_are_checked() {
        let mut bytes = Vec::new();
        bytes.extend(enc(0));
        bytes.extend(enc(3));
        bytes.extend([1u8, 255, 3]);
        let mut rle = Rle0::new(0);
        let mut target = [255u8, 1, 254];
        rle.add(&bytes, &mut target).unwrap();
        assert_eq!(target, [0, 0, 1]);
        let invalid = [0x81, 0, 1];
        assert!(Covers::default().next(&mut invalid.as_slice()).is_err());
    }

    #[compio::test]
    async fn streams_more_than_one_io_buffer_through_zstd() {
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path().join("base");
        let patch = tmp.path().join("patch");
        let output = tmp.path().join("out");
        std::fs::write(&base, b"abcdefgh").unwrap();
        let literal = vec![0x42u8; IO_CHUNK * 2 + 33];
        let mut data = Vec::new();
        step(&cover(0, false, 0, 1), &enc(1), &[], &mut data);
        step(
            &cover(0, false, literal.len() as u64, 0),
            &[],
            &literal,
            &mut data,
        );
        std::fs::write(&patch, patch_data(8, literal.len() as u64 + 1, &data, true)).unwrap();
        apply(&base, &patch, &output).await.unwrap();
        let actual = std::fs::read(output).unwrap();
        assert_eq!(&actual[..1], b"a");
        assert_eq!(&actual[1..], literal);
    }

    #[compio::test]
    async fn rejects_mismatched_old_file_without_creating_temporary() {
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path().join("base");
        let patch = tmp.path().join("patch");
        let output = tmp.path().join("out");
        std::fs::write(&base, b"short").unwrap();
        std::fs::write(&patch, patch_data(20, 1, &[1, 0, 0], false)).unwrap();
        assert!(apply(&base, &patch, &output).await.is_err());
        assert!(!output.exists());
    }

    #[test]
    fn rejects_non_sf20_and_unbounded_step_allocation() {
        let mut bad_magic = b"HDIFF13&zstd\0".to_vec();
        bad_magic.extend([1, 1, 1, 8, 1, 0, 0]);
        assert_eq!(
            Header::parse(&bad_magic, bad_magic.len() as u64)
                .err()
                .unwrap()
                .kind(),
            ErrorKind::Unsupported
        );
        let mut too_large = b"HDIFFSF20&\0".to_vec();
        for n in [1, 1, 1, MAX_STEP_MEMORY as u64 + 1, 1, 0] {
            too_large.extend(enc(n));
        }
        too_large.push(0);
        assert!(Header::parse(&too_large, too_large.len() as u64).is_err());
    }
    #[compio::test]
    async fn official_hdiffz_sf20_zstd_matches_hpatchz() {
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path().join("base");
        let patch = tmp.path().join("patch");
        let output = tmp.path().join("output");
        let old = (0..8192)
            .map(|i| ((i * 47 + 13) % 256) as u8)
            .collect::<Vec<_>>();
        let mut expected = old.clone();
        for (i, value) in expected.iter_mut().enumerate().skip(2550).take(300) {
            *value = (((i - 2550) * 17) % 256) as u8;
        }
        std::fs::write(&base, old).unwrap();
        std::fs::write(&patch, include_bytes!("hdiff_sf20_reference_zstd.patch")).unwrap();
        apply(&base, &patch, &output).await.unwrap();
        assert_eq!(std::fs::read(output).unwrap(), expected);
    }
    #[compio::test]
    async fn official_hdiffz_handles_zero_old_and_trailing_literals() {
        for (old, expected, patch_data) in [
            (
                Vec::new(),
                (0..13007)
                    .map(|i| ((i * 197 + 17) % 256) as u8)
                    .collect::<Vec<_>>(),
                include_bytes!("hdiff_sf20_reference_empty.patch").as_slice(),
            ),
            (
                (0..8192).map(|i| ((i * 47 + 13) % 256) as u8).collect(),
                {
                    let mut result = (0..8192)
                        .map(|i| ((i * 47 + 13) % 256) as u8)
                        .collect::<Vec<_>>();
                    result.extend((0..901).map(|i| ((i * 13 + 3) % 256) as u8));
                    result
                },
                include_bytes!("hdiff_sf20_reference_tail.patch").as_slice(),
            ),
            (
                (0..8192).map(|i| ((i * 47 + 13) % 256) as u8).collect(),
                {
                    let mut result = (100..600)
                        .map(|i| ((i * 47 + 13) % 256) as u8)
                        .collect::<Vec<_>>();
                    result.extend((0..591).map(|i| ((i * 13 + 3) % 256) as u8));
                    result
                },
                include_bytes!("hdiff_sf20_reference_small.patch").as_slice(),
            ),
        ] {
            let temp = tempfile::tempdir().unwrap();
            let base = temp.path().join("old");
            let patch = temp.path().join("patch");
            let output = temp.path().join("output");
            std::fs::write(&base, old).unwrap();
            std::fs::write(&patch, patch_data).unwrap();
            apply(&base, &patch, &output).await.unwrap();
            assert_eq!(std::fs::read(output).unwrap(), expected);
        }
    }

    #[compio::test]
    async fn rejects_trailing_patch_bytes_even_with_valid_output() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path().join("base");
        let patch = temp.path().join("patch");
        let output = temp.path().join("output");
        std::fs::write(&base, std::iter::repeat_n(0u8, 8192).collect::<Vec<_>>()).unwrap();
        let mut input = include_bytes!("hdiff_sf20_reference_tail.patch").to_vec();
        input.extend_from_slice(b"ignored trailing data");
        std::fs::write(&patch, input).unwrap();
        assert!(apply(&base, &patch, &output).await.is_err());
        assert!(!output.exists());
    }

    fn override_encoded_size(patch: &mut Vec<u8>, next: u64) {
        let offset = patch.iter().position(|byte| *byte == 0).unwrap() + 1;
        let mut input = &patch[offset..];
        for _ in 0..5 {
            packed_uint(&mut input, 0).unwrap();
        }
        let start = patch.len() - input.len();
        packed_uint(&mut input, 0).unwrap();
        let end = patch.len() - input.len();
        patch.splice(start..end, enc(next));
    }

    #[compio::test]
    async fn rejects_truncated_zstd_trailer_and_concatenated_frame() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path().join("base");
        let patch = temp.path().join("patch");
        let output = temp.path().join("output");
        let old = (0..8192)
            .map(|i| ((i * 47 + 13) % 256) as u8)
            .collect::<Vec<_>>();
        std::fs::write(&base, old).unwrap();
        let reference = include_bytes!("hdiff_sf20_reference_tail.patch");
        let mut extra_frame = reference.to_vec();
        let extension = zstd::bulk::compress(b"extra", 1).unwrap();
        extra_frame.extend(&extension);
        // The extra frame is included *inside* the declared compressed input
        // rather than rejected only because bytes follow the patch boundary.
        let old_size = Header::parse(reference, reference.len() as u64)
            .unwrap()
            .encoded_size;
        override_encoded_size(&mut extra_frame, old_size + extension.len() as u64);
        std::fs::write(&patch, &extra_frame).unwrap();
        let error = apply(&base, &patch, &output).await.unwrap_err();
        assert_eq!(error.kind(), ErrorKind::InvalidData);
        assert_eq!(
            error.to_string(),
            "HDiff contains trailing compressed frame data"
        );

        // A reference frame need not have a checksum. Re-encode the same
        // diff with one so the truncated byte is known to be in the trailer.
        let header = Header::parse(reference, reference.len() as u64).unwrap();
        let diff = zstd::decode_all(&reference[header.data_offset as usize..]).unwrap();
        let mut encoder = zstd::stream::Encoder::new(Vec::new(), 1).unwrap();
        encoder.include_checksum(true).unwrap();
        std::io::Write::write_all(&mut encoder, &diff).unwrap();
        let mut checksummed = encoder.finish().unwrap();
        checksummed.pop();
        let mut truncated = reference[..header.data_offset as usize].to_vec();
        override_encoded_size(&mut truncated, checksummed.len() as u64);
        truncated.extend(checksummed);
        std::fs::write(&patch, truncated).unwrap();
        let error = apply(&base, &patch, &temp.path().join("truncated-output"))
            .await
            .unwrap_err();
        assert_eq!(error.kind(), ErrorKind::UnexpectedEof);
        assert_eq!(error.to_string(), "HDiff zstd frame trailer is truncated");
    }

    #[compio::test]
    async fn checkpoint_generations_have_one_consumer() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path().join("base.bin");
        let patch = temp.path().join("delta.patch");
        let output = temp.path().join("output");
        std::fs::write(&base, b"0123456789").unwrap();
        let mut data = Vec::new();
        step(&cover(1, false, 0, 3), &enc(3), &[], &mut data);
        step(&cover(1, true, 0, 3), &enc(3), &[], &mut data);
        std::fs::write(&patch, patch_data(10, 6, &data, true)).unwrap();

        let initial = HdiffCheckpoint::default();
        let stale = initial.clone();
        // Four step bytes, one cover's bookkeeping, then two output bytes.
        let next = initial
            .advance(&base, &patch, &output, 6, 38)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(next.written(), 2);
        let error = stale
            .advance(&base, &patch, &output, 6, 2)
            .await
            .unwrap_err();
        assert_eq!(error.to_string(), "HDiff checkpoint was already consumed");

        let stale = next.clone();
        assert!(next
            .advance(&base, &patch, &output, 6, usize::MAX)
            .await
            .unwrap()
            .is_none());
        assert_eq!(std::fs::read(&output).unwrap(), b"123345");
        assert!(stale.advance(&base, &patch, &output, 6, 2).await.is_err());
    }

    #[compio::test]
    async fn checkpoint_rejects_replaced_inputs_and_output() {
        for file in ["base.bin", "delta.patch", "output"] {
            let temp = tempfile::tempdir().unwrap();
            let base = temp.path().join("base.bin");
            let patch = temp.path().join("delta.patch");
            let output = temp.path().join("output");
            std::fs::write(&base, b"0123456789").unwrap();
            let mut data = Vec::new();
            step(&cover(1, false, 0, 3), &enc(3), &[], &mut data);
            step(&cover(1, true, 0, 3), &enc(3), &[], &mut data);
            std::fs::write(&patch, patch_data(10, 6, &data, false)).unwrap();
            let checkpoint = HdiffCheckpoint::default()
                .advance(&base, &patch, &output, 6, 2)
                .await
                .unwrap()
                .unwrap();

            let changed = temp.path().join(file);
            let old = temp.path().join("old");
            std::fs::rename(&changed, &old).unwrap();
            std::fs::copy(&old, &changed).unwrap();
            let stale = checkpoint.clone();
            let error = checkpoint
                .advance(&base, &patch, &output, 6, 2)
                .await
                .unwrap_err();
            assert_eq!(error.kind(), ErrorKind::InvalidData);
            assert!(error.to_string().contains("changed between WorkUnits"));
            let error = stale
                .advance(&base, &patch, &output, 6, 2)
                .await
                .unwrap_err();
            assert_eq!(error.to_string(), "HDiff checkpoint was already consumed");
        }
    }

    #[compio::test]
    async fn rejects_truncated_payload() {
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path().join("base.bin");
        let patch = tmp.path().join("bad.patch");
        let output = tmp.path().join("out.bin");
        std::fs::write(&base, b"0123456789").unwrap();
        let mut data = Vec::new();
        step(&cover(1, false, 0, 3), &enc(3), &[], &mut data);
        step(&cover(1, true, 0, 3), &enc(3), &[], &mut data);
        let mut encoded = patch_data(10, 6, &data, true);
        encoded.truncate(encoded.len() - 2);
        std::fs::write(&patch, encoded).unwrap();
        assert!(apply(&base, &patch, &output).await.is_err());
    }
}
