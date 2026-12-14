// SPDX-License-Identifier: GPL-3.0-only
use std::{f32::consts::TAU, sync::OnceLock};
use windows_sys::Win32::Media::Audio::{PlaySoundW, SND_MEMORY, SND_NODEFAULT, SND_SYNC};

// Short mono PCM cues. A bounded worker serializes rapid clicks and action results.
fn wav(cue: usize) -> Vec<u8> {
    // Each note is a soft strike with two faster-decaying glass partials.
    let (ms, notes): (u32, &[(f32, f32, f32)]) = match cue {
        1 => (238, &[(0., 659.25, 0.72), (0.068, 987.77, 0.60)]),
        2 => (210, &[(0., 783.99, 0.70), (0.059, 523.25, 0.58)]),
        3 => (186, &[(0., 440., 0.75), (0.065, 369.99, 0.6)]),
        _ => (56, &[(0., 880., 0.84)]),
    };
    let samples = 22050 * ms / 1000;
    let bytes = samples * 2;
    let mut out = b"RIFF".to_vec();
    out.extend((36u32 + bytes).to_le_bytes());
    out.extend(b"WAVEfmt ");
    out.extend(16u32.to_le_bytes());
    for x in [1u16, 1] {
        out.extend(x.to_le_bytes());
    }
    for x in [22050u32, 44100] {
        out.extend(x.to_le_bytes());
    }
    for x in [2u16, 16] {
        out.extend(x.to_le_bytes());
    }
    out.extend(b"data");
    out.extend(bytes.to_le_bytes());
    for i in 0..samples {
        let t = i as f32 / 22050.;
        let mut wave = 0.;
        for &(delay, hz, gain) in notes {
            let age = t - delay;
            if age < 0. {
                continue;
            }
            let phase = TAU * hz * age;
            let attack = 1. - (-age * 850.).exp();
            let decay = if cue == 0 { 92. } else { 24. };
            let body = (-age * decay).exp();
            wave += gain
                * attack
                * body
                * (phase.sin()
                    + body * (0.23 * (phase * 2.01).sin() + 0.09 * (phase * 3.04).sin()));
        }
        let release = ((samples - 1 - i) as f32 / 190.).min(1.);
        let sample = (wave * release * 2350.).round() as i16;
        out.extend(sample.to_le_bytes());
    }
    out
}

pub fn play(cue: i32) {
    static QUEUE: OnceLock<std::sync::mpsc::SyncSender<usize>> = OnceLock::new();
    let queue = QUEUE.get_or_init(|| {
        let (tx, rx) = std::sync::mpsc::sync_channel::<usize>(4);
        std::thread::spawn(move || {
            let data: [Vec<u8>; 4] = std::array::from_fn(wav);
            for index in rx {
                // SAFETY: PlaySoundW borrows immutable PCM data until it returns.
                unsafe {
                    PlaySoundW(
                        data[index].as_ptr().cast(),
                        std::ptr::null_mut(),
                        SND_MEMORY | SND_SYNC | SND_NODEFAULT,
                    );
                }
            }
        });
        tx
    });
    let _ = queue.try_send(cue.clamp(0, 3) as usize);
}

#[test]
fn sound_buffers_are_quiet_and_complete() {
    for cue in 0..4 {
        let sound = wav(cue);
        assert_eq!(&sound[0..4], b"RIFF");
        assert_eq!(
            u32::from_le_bytes(sound[40..44].try_into().unwrap()) as usize,
            sound.len() - 44
        );
        assert!(
            sound[44..]
                .as_chunks::<2>()
                .0
                .iter()
                .all(|s| i16::from_le_bytes(*s).unsigned_abs() <= 2750)
        );
    }
}
