//! Sounds (D126): baked at kiln's mix rate, 48 kHz, as 16-bit PCM (short
//! effects) or [`qoa`] (music and long loops), mono or
//! stereo.
//!
//! Sections: one [`SoundInfo`]; then for PCM, [`SectionKind::SOUND_PCM`]
//! (interleaved `i16`s); for QOA, [`SectionKind::QOA_STATES`] (a
//! [`QoaState`] per channel per frame) and [`SectionKind::QOA_SLICES`]
//! (`u64`s). [`read`] checks that the counts agree, so a player can
//! index them without checks of its own.

use crate::qoa::{self, QoaState};
use crate::{AssetKind, BakedFile, FormatError, SectionKind, Writer};
use bytemuck::{Pod, Zeroable};
use kiln_core::Name;

/// The rate every baked sound is at, and kiln mixes at (D124, D127).
pub const MIX_RATE: u32 = 48_000;

/// How a sound's samples are stored.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Encoding {
    /// 16-bit samples, interleaved: copied straight into the mix.
    Pcm16,
    /// QOA: 3.2 bits a sample, decoded while mixing (D126).
    Qoa,
}

impl Encoding {
    /// Its number in [`SoundInfo::encoding`].
    #[must_use]
    pub const fn to_u32(self) -> u32 {
        match self {
            Encoding::Pcm16 => 0,
            Encoding::Qoa => 1,
        }
    }

    /// The encoding numbered `v`.
    #[must_use]
    pub const fn from_u32(v: u32) -> Option<Encoding> {
        match v {
            0 => Some(Encoding::Pcm16),
            1 => Some(Encoding::Qoa),
            _ => None,
        }
    }
}

/// A sound's description: its one [`SectionKind::SOUND_INFO`] record.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Pod, Zeroable)]
pub struct SoundInfo {
    /// An [`Encoding`] number.
    pub encoding: u32,
    /// 1 (mono) or 2 (stereo).
    pub channels: u32,
    /// Samples per channel.
    pub frames: u32,
    /// Samples a second: always [`MIX_RATE`].
    pub rate: u32,
    /// Zero.
    pub reserved: [u32; 4],
}

const _: () = assert!(size_of::<SoundInfo>() == 32);

/// A baked sound's records, as [`read`] found them (pointing into the
/// file's buffer).
#[derive(Clone, Copy, Debug)]
pub struct SoundRecords<'a> {
    /// The description.
    pub info: SoundInfo,
    /// How the samples are stored.
    pub encoding: Encoding,
    /// PCM's interleaved samples (empty for QOA).
    pub pcm: &'a [i16],
    /// QOA's filter states (empty for PCM).
    pub states: &'a [QoaState],
    /// QOA's slices (empty for PCM).
    pub slices: &'a [u64],
}

/// Reads and checks a sound file's records: 1 or 2 channels, the mix
/// rate, and sections exactly as long as the frame count needs.
///
/// # Errors
/// The first failing check's [`FormatError`].
pub fn read<'a>(file: &BakedFile<'a>) -> Result<SoundRecords<'a>, FormatError> {
    file.expect(AssetKind::Sound)?;
    let info: SoundInfo = file.record(SectionKind::SOUND_INFO)?;
    let encoding =
        Encoding::from_u32(info.encoding).ok_or(FormatError::Invalid("unknown sound encoding"))?;
    if !(1..=2).contains(&info.channels) {
        return Err(FormatError::Invalid("a sound has 1 or 2 channels"));
    }
    if info.rate != MIX_RATE {
        return Err(FormatError::Invalid("sound not at 48 kHz: rebake"));
    }
    let channels = info.channels as usize;
    let frames = info.frames as usize;
    let mut out = SoundRecords {
        info,
        encoding,
        pcm: &[],
        states: &[],
        slices: &[],
    };
    match encoding {
        Encoding::Pcm16 => {
            out.pcm = file.records(SectionKind::SOUND_PCM)?;
            if out.pcm.len() != frames * channels {
                return Err(FormatError::SectionSize(SectionKind::SOUND_PCM));
            }
        }
        Encoding::Qoa => {
            out.states = file.records(SectionKind::QOA_STATES)?;
            out.slices = file.records(SectionKind::QOA_SLICES)?;
            if out.states.len() != qoa::frame_count(frames) * channels {
                return Err(FormatError::SectionSize(SectionKind::QOA_STATES));
            }
            if out.slices.len() != qoa::slice_count(frames) * channels {
                return Err(FormatError::SectionSize(SectionKind::QOA_SLICES));
            }
        }
    }
    Ok(out)
}

/// Writes a 16-bit PCM sound: `pcm` interleaved, `channels` (1 or 2) a
/// frame, at [`MIX_RATE`].
///
/// # Panics
/// If `channels` isn't 1 or 2 or `pcm` isn't whole frames.
#[must_use]
pub fn write_pcm(name: Name, baker_version: u32, key: u64, channels: u32, pcm: &[i16]) -> Vec<u8> {
    assert!((1..=2).contains(&channels) && pcm.len().is_multiple_of(channels as usize));
    let info = SoundInfo {
        encoding: Encoding::Pcm16.to_u32(),
        channels,
        frames: frames_of(pcm.len() / channels as usize),
        rate: MIX_RATE,
        reserved: [0; 4],
    };
    let mut w = Writer::new(AssetKind::Sound, name, baker_version);
    w.set_key(key)
        .records(SectionKind::SOUND_INFO, &[info])
        .records(SectionKind::SOUND_PCM, pcm);
    w.finish()
}

/// Writes a QOA sound of `frames` samples a channel.
///
/// # Panics
/// If `channels` isn't 1 or 2, or the encoded data doesn't fit `frames`.
#[must_use]
pub fn write_qoa(
    name: Name,
    baker_version: u32,
    key: u64,
    channels: u32,
    frames: usize,
    enc: &qoa::Encoded,
) -> Vec<u8> {
    assert!((1..=2).contains(&channels));
    let c = channels as usize;
    assert_eq!(enc.states.len(), qoa::frame_count(frames) * c);
    assert_eq!(enc.slices.len(), qoa::slice_count(frames) * c);
    let info = SoundInfo {
        encoding: Encoding::Qoa.to_u32(),
        channels,
        frames: frames_of(frames),
        rate: MIX_RATE,
        reserved: [0; 4],
    };
    let mut w = Writer::new(AssetKind::Sound, name, baker_version);
    w.set_key(key)
        .records(SectionKind::SOUND_INFO, &[info])
        .records(SectionKind::QOA_STATES, &enc.states)
        .records(SectionKind::QOA_SLICES, &enc.slices);
    w.finish()
}

fn frames_of(n: usize) -> u32 {
    u32::try_from(n).expect("a sound under 24 hours long")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::AlignedBytes;
    use kiln_core::name;

    fn parse_and<T>(bytes: &[u8], f: impl FnOnce(Result<SoundRecords<'_>, FormatError>) -> T) -> T {
        let mut buf = AlignedBytes::new();
        buf.resize(bytes.len()).copy_from_slice(bytes);
        let file = BakedFile::parse(buf.as_bytes()).expect("a valid file");
        f(read(&file))
    }

    #[test]
    fn pcm_round_trip() {
        let pcm: Vec<i16> = (0..2_000).map(|i| (i * 13 % 2_000) as i16).collect();
        let bytes = write_pcm(name!("sounds/a.wav"), 1, 9, 2, &pcm);
        parse_and(&bytes, |r| {
            let r = r.unwrap();
            assert_eq!(r.encoding, Encoding::Pcm16);
            assert_eq!((r.info.channels, r.info.frames), (2, 1_000));
            assert_eq!(r.pcm, &pcm[..]);
        });
    }

    #[test]
    fn qoa_round_trip_and_count_checks() {
        let frames = qoa::FRAME_LEN + 77;
        let pcm: Vec<i16> = (0..frames)
            .map(|i| ((i * 37) % 4_000) as i16 - 2_000)
            .collect();
        let enc = qoa::encode(&pcm, 1);
        let bytes = write_qoa(name!("music/a.ogg"), 1, 9, 1, frames, &enc);
        parse_and(&bytes, |r| {
            let r = r.unwrap();
            assert_eq!(r.encoding, Encoding::Qoa);
            assert_eq!(r.states, &enc.states[..]);
            assert_eq!(r.slices, &enc.slices[..]);
        });
        // A slice short: refused, not trusted.
        let mut short = enc.clone();
        short.slices.pop();
        let mut w = Writer::new(AssetKind::Sound, name!("x"), 1);
        let info = SoundInfo {
            encoding: 1,
            channels: 1,
            frames: frames_of(frames),
            rate: MIX_RATE,
            reserved: [0; 4],
        };
        w.records(SectionKind::SOUND_INFO, &[info])
            .records(SectionKind::QOA_STATES, &short.states)
            .records(SectionKind::QOA_SLICES, &short.slices);
        parse_and(&w.finish(), |r| {
            assert_eq!(
                r.unwrap_err(),
                FormatError::SectionSize(SectionKind::QOA_SLICES)
            );
        });
    }

    #[test]
    fn other_rates_and_channel_counts_are_refused() {
        for (channels, rate) in [(3, MIX_RATE), (0, MIX_RATE), (1, 44_100)] {
            let info = SoundInfo {
                encoding: 0,
                channels,
                frames: 0,
                rate,
                reserved: [0; 4],
            };
            let mut w = Writer::new(AssetKind::Sound, name!("x"), 1);
            w.records(SectionKind::SOUND_INFO, &[info])
                .records::<i16>(SectionKind::SOUND_PCM, &[]);
            parse_and(&w.finish(), |r| assert!(r.is_err()));
        }
    }
}
