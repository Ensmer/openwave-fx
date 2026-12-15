//! Just enough WAV to try effects on recordings: reads 16/24/32-bit PCM and
//! 32-bit float, writes 32-bit float.

use anyhow::{Context, Result, bail};

pub struct Wav {
    pub sample_rate: u32,
    pub channels: u16,
    /// Interleaved samples, -1.0 ..= 1.0.
    pub samples: Vec<f32>,
}

const PCM: u16 = 1;
const FLOAT: u16 = 3;
const EXTENSIBLE: u16 = 0xFFFE;

fn u16_at(b: &[u8], i: usize) -> u16 {
    u16::from_le_bytes([b[i], b[i + 1]])
}

fn u32_at(b: &[u8], i: usize) -> u32 {
    u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]])
}

pub fn read(bytes: &[u8]) -> Result<Wav> {
    if bytes.len() < 12 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        bail!("not a WAV file");
    }
    let mut format = None;
    let mut data = None;
    let mut i = 12;
    while i + 8 <= bytes.len() {
        let id = &bytes[i..i + 4];
        let len = u32_at(bytes, i + 4) as usize;
        let body = bytes
            .get(i + 8..i + 8 + len)
            .context("WAV chunk runs past the end of the file")?;
        match id {
            b"fmt " if len >= 16 => {
                let mut tag = u16_at(body, 0);
                if tag == EXTENSIBLE && len >= 26 {
                    tag = u16_at(body, 24); // first two bytes of the sub-format GUID
                }
                format = Some((tag, u16_at(body, 2), u32_at(body, 4), u16_at(body, 14)));
            }
            b"data" => data = Some(body),
            _ => {}
        }
        i += 8 + len + (len & 1); // chunks are padded to even length
    }
    let (tag, channels, sample_rate, bits) = format.context("WAV file has no format chunk")?;
    let data = data.context("WAV file has no data chunk")?;
    if channels == 0 {
        bail!("WAV file has no channels");
    }
    let samples: Vec<f32> = match (tag, bits) {
        (PCM, 16) => data
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| i16::from_le_bytes([c[0], c[1]]) as f32 / 32_768.0)
            .collect(),
        (PCM, 24) => data
            .as_chunks::<3>()
            .0
            .iter()
            .map(|c| (i32::from_le_bytes([0, c[0], c[1], c[2]]) >> 8) as f32 / 8_388_608.0)
            .collect(),
        (PCM, 32) => data
            .as_chunks::<4>()
            .0
            .iter()
            .map(|c| i32::from_le_bytes([c[0], c[1], c[2], c[3]]) as f32 / 2_147_483_648.0)
            .collect(),
        (FLOAT, 32) => data
            .as_chunks::<4>()
            .0
            .iter()
            .map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]]))
            .collect(),
        _ => bail!("unsupported WAV format {tag} with {bits}-bit samples"),
    };
    Ok(Wav {
        sample_rate,
        channels,
        samples,
    })
}

pub fn write(w: &Wav) -> Vec<u8> {
    let data_len = (w.samples.len() * 4) as u32;
    let block = w.channels as u32 * 4;
    let mut out = Vec::with_capacity(44 + data_len as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data_len).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&FLOAT.to_le_bytes());
    out.extend_from_slice(&w.channels.to_le_bytes());
    out.extend_from_slice(&w.sample_rate.to_le_bytes());
    out.extend_from_slice(&(w.sample_rate * block).to_le_bytes());
    out.extend_from_slice(&(block as u16).to_le_bytes());
    out.extend_from_slice(&32u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_len.to_le_bytes());
    for s in &w.samples {
        out.extend_from_slice(&s.to_le_bytes());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn float_round_trip() {
        let w = Wav {
            sample_rate: 48_000,
            channels: 2,
            samples: vec![0.0, 0.5, -0.25, 1.0],
        };
        let r = read(&write(&w)).unwrap();
        assert_eq!((r.sample_rate, r.channels), (48_000, 2));
        assert_eq!(r.samples, w.samples);
    }

    #[test]
    fn reads_pcm16_and_pcm24() {
        let header = |bits: u16, data: &[u8]| {
            let mut b = Vec::new();
            b.extend_from_slice(b"RIFF");
            b.extend_from_slice(&(36 + data.len() as u32).to_le_bytes());
            b.extend_from_slice(b"WAVEfmt ");
            b.extend_from_slice(&16u32.to_le_bytes());
            b.extend_from_slice(&PCM.to_le_bytes());
            b.extend_from_slice(&1u16.to_le_bytes());
            b.extend_from_slice(&44_100u32.to_le_bytes());
            b.extend_from_slice(&0u32.to_le_bytes());
            b.extend_from_slice(&0u16.to_le_bytes());
            b.extend_from_slice(&bits.to_le_bytes());
            b.extend_from_slice(b"data");
            b.extend_from_slice(&(data.len() as u32).to_le_bytes());
            b.extend_from_slice(data);
            b
        };
        let r16 = read(&header(16, &[0x00, 0x40, 0x00, 0xC0])).unwrap();
        assert_eq!(r16.samples, vec![0.5, -0.5]);
        let r24 = read(&header(24, &[0x00, 0x00, 0x40, 0x00, 0x00, 0xC0])).unwrap();
        assert_eq!(r24.samples, vec![0.5, -0.5]);
        assert!(read(b"RIFF....WAVX").is_err());
    }
}
