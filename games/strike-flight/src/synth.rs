//! Sound effects made in code (D136): a port of **sfxr**'s synthesis.
//!
//! sfxr is by Tomas Pettersson (DrPetter), 2007, under the MIT licence:
//!
//! > Copyright (c) 2007 Tomas Pettersson
//! >
//! > Permission is hereby granted, free of charge, to any person obtaining
//! > a copy of this software and associated documentation files (the
//! > "Software"), to deal in the Software without restriction, including
//! > without limitation the rights to use, copy, modify, merge, publish,
//! > distribute, sublicense, and/or sell copies of the Software, and to
//! > permit persons to whom the Software is furnished to do so, subject to
//! > the following conditions:
//! >
//! > The above copyright notice and this permission notice shall be
//! > included in all copies or substantial portions of the Software.
//! >
//! > THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND,
//! > EXPRESS OR IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF
//! > MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND
//! > NONINFRINGEMENT. IN NO EVENT SHALL THE AUTHORS OR COPYRIGHT HOLDERS BE
//! > LIABLE FOR ANY CLAIM, DAMAGES OR OTHER LIABILITY, WHETHER IN AN ACTION
//! > OF CONTRACT, TORT OR OTHERWISE, ARISING FROM, OUT OF OR IN CONNECTION
//! > WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE SOFTWARE.
//!
//! Only `+ − × ÷` and kiln-math's `sin` are used: every `pow` in sfxr has
//! an integer exponent, and its slides are repeated multiplications. The
//! timing is sfxr's 44.1 kHz, played at 48 kHz: 9% higher and shorter
//! than in jsfxr, which only matters when matching a sound made there.

use kiln::math::{Rng, sin};

/// The oscillator.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Wave {
    /// A pulse whose width is [`Params::duty`].
    #[default]
    Square,
    /// A falling ramp.
    Saw,
    /// A pure tone.
    Sine,
    /// Random values, refreshed each period.
    Noise,
}

/// sfxr's sliders: unsigned ones 0 to 1, signed ones −1 to 1.
#[allow(missing_docs, reason = "sfxr's own slider names")]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Params {
    pub wave: Wave,
    pub attack: f32,
    pub sustain: f32,
    pub punch: f32,
    pub decay: f32,
    pub base_freq: f32,
    pub freq_limit: f32,
    pub slide: f32,
    pub delta_slide: f32,
    pub vib_strength: f32,
    pub vib_speed: f32,
    pub arp_mod: f32,
    pub arp_speed: f32,
    pub duty: f32,
    pub duty_sweep: f32,
    pub repeat_speed: f32,
    pub phaser_offset: f32,
    pub phaser_sweep: f32,
    pub lpf_freq: f32,
    pub lpf_sweep: f32,
    pub lpf_resonance: f32,
    pub hpf_freq: f32,
    pub hpf_sweep: f32,
}

impl Default for Params {
    /// sfxr's starting sound: a short square blip.
    fn default() -> Params {
        Params {
            wave: Wave::Square,
            attack: 0.0,
            sustain: 0.3,
            punch: 0.0,
            decay: 0.4,
            base_freq: 0.3,
            freq_limit: 0.0,
            slide: 0.0,
            delta_slide: 0.0,
            vib_strength: 0.0,
            vib_speed: 0.0,
            arp_mod: 0.0,
            arp_speed: 0.0,
            duty: 0.0,
            duty_sweep: 0.0,
            repeat_speed: 0.0,
            phaser_offset: 0.0,
            phaser_sweep: 0.0,
            lpf_freq: 1.0,
            lpf_sweep: 0.0,
            lpf_resonance: 0.0,
            hpf_freq: 0.0,
            hpf_sweep: 0.0,
        }
    }
}

fn sq(x: f32) -> f32 {
    x * x
}

fn cube(x: f32) -> f32 {
    x * x * x
}

/// The longest sound made: 4 s.
const MAX_SAMPLES: usize = 44_100 * 4;

/// What restarts with each repeat.
#[derive(Clone, Copy)]
struct Pitch {
    period: f64,
    slide: f64,
    duty: f32,
    arp_mod: f64,
    arp_time: u32,
    arp_limit: u32,
}

impl Pitch {
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "sfxr's sample counts, positive and small"
    )]
    fn new(p: &Params) -> Pitch {
        Pitch {
            period: 100.0 / (f64::from(sq(p.base_freq)) + 0.001),
            slide: 1.0 - f64::from(cube(p.slide)) * 0.01,
            duty: 0.5 - p.duty * 0.5,
            arp_mod: if p.arp_mod >= 0.0 {
                1.0 - f64::from(sq(p.arp_mod)) * 0.9
            } else {
                1.0 + f64::from(sq(p.arp_mod)) * 10.0
            },
            arp_time: 0,
            arp_limit: if p.arp_speed >= 1.0 {
                0
            } else {
                (sq(1.0 - p.arp_speed) * 20_000.0 + 32.0) as u32
            },
        }
    }
}

/// Renders the sound described by `p` into `out` (cleared first): mono,
/// normalised so its loudest sample is 0.7 (sfxr's levels swing 10×
/// between presets and clip; a game sets each sound's loudness itself).
/// `rng` drives the noise.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss,
    clippy::too_many_lines,
    reason = "sfxr's loop, kept whole so it can be checked against the original"
)]
pub fn render(p: &Params, rng: &mut Rng, out: &mut Vec<f32>) {
    out.clear();
    let max_period = 100.0 / (f64::from(sq(p.freq_limit)) + 0.001);
    let delta_slide = -f64::from(cube(p.delta_slide)) * 0.000_001;
    let duty_slide = -p.duty_sweep * 0.000_05;
    let mut pitch = Pitch::new(p);
    let mut duty = pitch.duty;
    // The low-pass filter.
    let (mut lp, mut lp_d) = (0.0f32, 0.0f32);
    let mut lp_w = cube(p.lpf_freq) * 0.1;
    let lp_w_d = 1.0 + p.lpf_sweep * 0.0001;
    let lp_damp = (5.0 / (1.0 + sq(p.lpf_resonance) * 20.0) * (0.01 + lp_w)).min(0.8);
    // The high-pass filter.
    let mut hp = 0.0f32;
    let mut hp_w = sq(p.hpf_freq) * 0.1;
    let hp_w_d = 1.0 + p.hpf_sweep * 0.0003;
    // Vibrato.
    let mut vib_phase = 0.0f32;
    let vib_speed = sq(p.vib_speed) * 0.01;
    let vib_amp = p.vib_strength * 0.5;
    // The envelope: attack, sustain (with punch), decay.
    let env = [
        (sq(p.attack) * 100_000.0) as u32,
        (sq(p.sustain) * 100_000.0) as u32,
        (sq(p.decay) * 100_000.0) as u32,
    ];
    let (mut stage, mut env_time) = (0usize, 0u32);
    // The phaser.
    let mut phaser = sq(p.phaser_offset) * 1020.0 * p.phaser_offset.signum();
    let phaser_d = sq(p.phaser_sweep) * p.phaser_sweep.signum();
    let mut ring = [0.0f32; 1024];
    let mut ring_at = 0usize;
    // Noise.
    let mut noise = [0.0f32; 32];
    for n in &mut noise {
        *n = rng.range_f32(-1.0, 1.0);
    }
    let repeat_limit = if p.repeat_speed == 0.0 {
        0
    } else {
        (sq(1.0 - p.repeat_speed) * 20_000.0 + 32.0) as u32
    };
    let mut repeat_time = 0u32;
    let mut phase = 0u32;

    while out.len() < MAX_SAMPLES {
        repeat_time += 1;
        if repeat_limit != 0 && repeat_time >= repeat_limit {
            repeat_time = 0;
            pitch = Pitch::new(p);
        }
        pitch.arp_time += 1;
        if pitch.arp_limit != 0 && pitch.arp_time >= pitch.arp_limit {
            pitch.arp_limit = 0;
            pitch.period *= pitch.arp_mod;
        }
        pitch.slide += delta_slide;
        pitch.period *= pitch.slide;
        if pitch.period > max_period {
            pitch.period = max_period;
            if p.freq_limit > 0.0 {
                break;
            }
        }
        let mut period_now = pitch.period as f32;
        if vib_amp > 0.0 {
            vib_phase += vib_speed;
            period_now *= 1.0 + sin(vib_phase) * vib_amp;
        }
        let period = (period_now as u32).max(8);
        duty = (duty + duty_slide).clamp(0.0, 0.5);
        env_time += 1;
        if env_time > env[stage] {
            env_time = 0;
            stage += 1;
            if stage == 3 {
                break;
            }
        }
        let t = env_time as f32 / env[stage].max(1) as f32;
        let volume = match stage {
            0 => t,
            1 => 1.0 + (1.0 - t) * 2.0 * p.punch,
            _ => 1.0 - t,
        };
        phaser += phaser_d;
        let back = (phaser.abs() as usize).min(1023);
        if hp_w_d != 1.0 {
            hp_w = (hp_w * hp_w_d).clamp(0.000_01, 0.1);
        }
        // 8× oversampled.
        let mut sum = 0.0f32;
        for _ in 0..8 {
            phase += 1;
            if phase >= period {
                phase %= period;
                if p.wave == Wave::Noise {
                    for n in &mut noise {
                        *n = rng.range_f32(-1.0, 1.0);
                    }
                }
            }
            let fp = phase as f32 / period as f32;
            let s = match p.wave {
                Wave::Square => {
                    if fp < duty {
                        0.5
                    } else {
                        -0.5
                    }
                }
                Wave::Saw => 1.0 - fp * 2.0,
                Wave::Sine => sin(fp * std::f32::consts::TAU),
                Wave::Noise => noise[(phase * 32 / period) as usize],
            };
            let before = lp;
            lp_w = (lp_w * lp_w_d).clamp(0.0, 0.1);
            if p.lpf_freq < 1.0 {
                lp_d += (s - lp) * lp_w;
                lp_d -= lp_d * lp_damp;
            } else {
                lp = s;
                lp_d = 0.0;
            }
            lp += lp_d;
            hp += lp - before;
            hp -= hp * hp_w;
            ring[ring_at & 1023] = hp;
            let s = hp + ring[(ring_at + 1024 - back) & 1023];
            ring_at = (ring_at + 1) & 1023;
            sum += s * volume;
        }
        out.push(sum / 8.0);
    }
    let peak = out.iter().fold(0.0f32, |m, s| m.max(s.abs()));
    if peak > 0.0 {
        let g = 0.7 / peak;
        for s in out.iter_mut() {
            *s *= g;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make(p: &Params) -> Vec<f32> {
        let mut out = Vec::new();
        render(p, &mut Rng::new(9), &mut out);
        out
    }

    /// Lengths follow the envelope; samples are finite and peak at 0.7.
    #[test]
    fn the_envelope_sets_the_length_and_the_peak_is_0_7() {
        let p = Params {
            attack: 0.0,
            sustain: 0.1,
            decay: 0.2,
            ..Params::default()
        };
        let s = make(&p);
        // 0.1² + 0.2² of 100,000 samples, give or take a sample per stage.
        assert!((s.len() as i64 - 5000).abs() <= 3, "{}", s.len());
        assert!(s.iter().all(|x| x.is_finite()));
        let peak = s.iter().fold(0.0f32, |m, x| m.max(x.abs()));
        assert!((peak - 0.7).abs() < 1e-6);
    }

    /// The same parameters and seed give the same bits (sound never
    /// changes the simulation, but a bug that made them random would be
    /// worth hearing about).
    #[test]
    fn same_params_same_sound() {
        let p = Params {
            wave: Wave::Noise,
            slide: -0.3,
            phaser_offset: 0.2,
            phaser_sweep: -0.1,
            lpf_freq: 0.5,
            lpf_resonance: 0.3,
            ..Params::default()
        };
        assert_eq!(make(&p), make(&p));
    }

    /// A frequency limit ends a falling sound early; a rising slide with
    /// a repeat keeps going for the whole envelope.
    #[test]
    fn the_frequency_limit_ends_a_falling_sound() {
        let falling = Params {
            base_freq: 0.5,
            freq_limit: 0.3,
            slide: -0.5,
            sustain: 0.5,
            decay: 0.5,
            ..Params::default()
        };
        assert!(make(&falling).len() < 50_000);
        let rising = Params {
            slide: 0.3,
            repeat_speed: 0.5,
            sustain: 0.3,
            decay: 0.3,
            ..Params::default()
        };
        assert!(make(&rising).len() > 17_000);
    }

    /// Every wave and filter combination stays finite (a resonant filter
    /// sweeping open is the usual way to blow one up).
    #[test]
    fn nothing_blows_up() {
        let mut r = Rng::new(1);
        for _ in 0..200 {
            let p = Params {
                wave: [Wave::Square, Wave::Saw, Wave::Sine, Wave::Noise][r.below(4) as usize],
                attack: r.range_f32(0.0, 0.3),
                sustain: r.range_f32(0.0, 0.4),
                punch: r.range_f32(0.0, 1.0),
                decay: r.range_f32(0.0, 0.5),
                base_freq: r.range_f32(0.0, 1.0),
                slide: r.range_f32(-1.0, 1.0),
                delta_slide: r.range_f32(-1.0, 1.0),
                vib_strength: r.range_f32(0.0, 1.0),
                vib_speed: r.range_f32(0.0, 1.0),
                arp_mod: r.range_f32(-1.0, 1.0),
                arp_speed: r.range_f32(0.0, 1.0),
                duty: r.range_f32(0.0, 1.0),
                duty_sweep: r.range_f32(-1.0, 1.0),
                repeat_speed: r.range_f32(0.0, 1.0),
                phaser_offset: r.range_f32(-1.0, 1.0),
                phaser_sweep: r.range_f32(-1.0, 1.0),
                lpf_freq: r.range_f32(0.0, 1.0),
                lpf_sweep: r.range_f32(-1.0, 1.0),
                lpf_resonance: r.range_f32(0.0, 1.0),
                hpf_freq: r.range_f32(0.0, 1.0),
                hpf_sweep: r.range_f32(-1.0, 1.0),
                freq_limit: 0.0,
            };
            let s = make(&p);
            assert!(s.len() <= MAX_SAMPLES);
            assert!(
                s.iter().all(|x| x.is_finite() && x.abs() <= 0.7 + 1e-6),
                "{p:?}"
            );
        }
    }
}
