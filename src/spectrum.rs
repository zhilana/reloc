//! Real-time audio-reactive 32-band FFT spectrum tap (Linux PulseAudio/PipeWire).
//! Captures `@DEFAULT_MONITOR@` via `parec` only while playing, kills its helper
//! on stop/drop or parent death (`PR_SET_PDEATHSIG`), and falls back cleanly to
//! `None` whenever no live audio tap is available.

use std::{f32::consts::TAU, sync::OnceLock};

pub const BANDS: usize = 32;
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
const FFT_N: usize = 512;

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
struct FftTables {
    hann: [f32; FFT_N],
    bins: [(usize, usize, f32); BANDS],
    inv_ln25: f32,
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn fft_tables() -> &'static FftTables {
    static TABLES: OnceLock<FftTables> = OnceLock::new();
    TABLES.get_or_init(|| {
        let mut hann = [0.0f32; FFT_N];
        for (i, slot) in hann.iter_mut().enumerate() {
            *slot = 0.5 * (1.0 - (TAU * i as f32 / (FFT_N - 1) as f32).cos());
        }
        let max_bin = FFT_N / 2;
        let max_f = (max_bin - 1) as f32;
        let mut bins = [(1usize, 2usize, 1.0f32); BANDS];
        for (b, slot) in bins.iter_mut().enumerate() {
            let lo = max_f.powf(b as f32 / BANDS as f32).floor() as usize;
            let hi = (max_f.powf((b + 1) as f32 / BANDS as f32))
                .ceil()
                .max((lo + 1) as f32) as usize;
            let tilt = 1.0 + (b as f32 / BANDS as f32) * 1.35;
            *slot = (lo.max(1), hi.min(max_bin), tilt);
        }
        FftTables {
            hann,
            bins,
            inv_ln25: 1.0 / (25.0f32).ln(),
        }
    })
}

/// Pure-Rust in-place radix-2 Cooley-Tukey FFT (N must be power of 2).
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn fft_radix2(re: &mut [f32], im: &mut [f32]) {
    let n = re.len();
    let mut j = 0usize;
    for i in 1..n {
        let mut bit = n >> 1;
        while j & bit != 0 {
            j ^= bit;
            bit >>= 1;
        }
        j ^= bit;
        if i < j {
            re.swap(i, j);
            im.swap(i, j);
        }
    }
    let mut len = 2usize;
    while len <= n {
        let half = len >> 1;
        let angle = -TAU / len as f32;
        let (w_im, w_re) = angle.sin_cos();
        for start in (0..n).step_by(len) {
            let mut cur_re = 1.0f32;
            let mut cur_im = 0.0f32;
            for k in 0..half {
                let u_re = re[start + k];
                let u_im = im[start + k];
                let vr = re[start + k + half];
                let vi = im[start + k + half];
                let v_re = vr * cur_re - vi * cur_im;
                let v_im = vr * cur_im + vi * cur_re;
                re[start + k] = u_re + v_re;
                im[start + k] = u_im + v_im;
                re[start + k + half] = u_re - v_re;
                im[start + k + half] = u_im - v_im;
                let next_re = cur_re * w_re - cur_im * w_im;
                cur_im = cur_re * w_im + cur_im * w_re;
                cur_re = next_re;
            }
        }
        len <<= 1;
    }
}

/// Convert a 512-sample mono PCM slice (-1.0..1.0) into 32 log-spaced bands (0.0..1.0).
/// Uses precomputed Hann window & bin edges and defers `sqrt()` to one call per band.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub fn analyze_frame(pcm: &[f32; FFT_N]) -> [f32; BANDS] {
    let tbl = fft_tables();
    let mut re = [0.0f32; FFT_N];
    let mut im = [0.0f32; FFT_N];
    for i in 0..FFT_N {
        re[i] = pcm[i] * tbl.hann[i];
    }
    fft_radix2(&mut re, &mut im);

    let inv_norm = 1.0 / (FFT_N as f32 * 0.25);
    let mut out = [0.0f32; BANDS];
    for (b, slot) in out.iter_mut().enumerate() {
        let (lo, hi, tilt) = tbl.bins[b];
        let mut peak_sq = 0.0f32;
        for k in lo..hi {
            let mag_sq = re[k] * re[k] + im[k] * im[k];
            if mag_sq > peak_sq {
                peak_sq = mag_sq;
            }
        }
        let peak = peak_sq.sqrt() * inv_norm;
        let db = (1.0 + peak * tilt * 24.0).ln() * tbl.inv_ln25;
        *slot = db.clamp(0.0, 1.0);
    }
    out
}

#[cfg(target_os = "linux")]
mod imp {
    use super::*;
    use std::{
        io::{self, Read},
        os::unix::process::CommandExt,
        process::{Command, Stdio},
        sync::{
            Arc, Mutex,
            atomic::{AtomicBool, Ordering},
        },
        thread::{self, JoinHandle},
        time::{Duration, Instant},
    };

    struct Shared {
        bands: [f32; BANDS],
        peak: f32,
        live_at: Option<Instant>,
    }

    pub struct Spectrum {
        shared: Arc<Mutex<Shared>>,
        stop: Option<Arc<AtomicBool>>,
        handle: Option<JoinHandle<()>>,
        available: bool,
    }

    impl Spectrum {
        pub fn new() -> Self {
            Self {
                shared: Arc::new(Mutex::new(Shared {
                    bands: [0.0; BANDS],
                    peak: 0.35,
                    live_at: None,
                })),
                stop: None,
                handle: None,
                available: true,
            }
        }

        pub fn set_active(&mut self, active: bool) {
            if !active {
                self.stop_worker();
                return;
            }
            if !self.available || self.handle.is_some() {
                return;
            }
            let stop = Arc::new(AtomicBool::new(false));
            let stop_c = stop.clone();
            let shared = self.shared.clone();
            let parent = unsafe { libc::getpid() };
            let mut cmd = Command::new("parec");
            cmd.args([
                "--format=s16le",
                "--rate=16000",
                "--channels=1",
                "--device=@DEFAULT_MONITOR@",
                "--latency-msec=50",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
            unsafe {
                cmd.pre_exec(move || {
                    if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) != 0 {
                        return Err(io::Error::last_os_error());
                    }
                    if libc::getppid() != parent {
                        libc::_exit(1);
                    }
                    Ok(())
                });
            }
            let Ok(mut child) = cmd.spawn() else {
                self.available = false;
                return;
            };
            let Some(mut stdout) = child.stdout.take() else {
                let _ = child.kill();
                let _ = child.wait();
                self.available = false;
                return;
            };
            let handle = thread::spawn(move || {
                let mut raw = [0u8; FFT_N * 2];
                let mut pcm = [0.0f32; FFT_N];
                let mut skip = false;
                while !stop_c.load(Ordering::Relaxed) {
                    if stdout.read_exact(&mut raw).is_err() {
                        break;
                    }
                    // Analyze every other 32ms chunk (~15.6 Hz) to match terminal refresh rate.
                    skip = !skip;
                    if skip {
                        continue;
                    }
                    let mut energy = 0.0f32;
                    for (i, chunk) in raw.chunks_exact(2).enumerate() {
                        let s = i16::from_le_bytes([chunk[0], chunk[1]]) as f32 / 32768.0;
                        pcm[i] = s;
                        energy += s * s;
                    }
                    let rms_sq = energy / FFT_N as f32;
                    if rms_sq > 0.0008 * 0.0008 {
                        let next = analyze_frame(&pcm);
                        if let Ok(mut g) = shared.lock() {
                            let frame_max = next.iter().copied().fold(0.15f32, f32::max);
                            g.peak = (g.peak * 0.96).max(frame_max).clamp(0.2, 1.0);
                            for i in 0..BANDS {
                                let scaled = (next[i] / g.peak).clamp(0.0, 1.0);
                                let prev = g.bands[i];
                                // Fast attack, smooth visual decay.
                                g.bands[i] = if scaled > prev {
                                    prev * 0.25 + scaled * 0.75
                                } else {
                                    prev * 0.68 + scaled * 0.32
                                };
                            }
                            g.live_at = Some(Instant::now());
                        }
                    } else if let Ok(mut g) = shared.lock() {
                        for b in &mut g.bands {
                            *b *= 0.72;
                        }
                    }
                }
                let _ = child.kill();
                let _ = child.wait();
            });
            self.stop = Some(stop);
            self.handle = Some(handle);
        }

        pub fn sample(&self) -> Option<[f32; BANDS]> {
            let g = self.shared.try_lock().ok()?;
            let fresh = g
                .live_at
                .is_some_and(|t| t.elapsed() < Duration::from_millis(600));
            fresh.then_some(g.bands)
        }

        fn stop_worker(&mut self) {
            if let Some(stop) = self.stop.take() {
                stop.store(true, Ordering::Relaxed);
            }
            if let Some(h) = self.handle.take() {
                // Drop handle without blocking UI on parec pipe read; PR_SET_PDEATHSIG
                // and stop flag clean up immediately when the next 25ms chunk lands.
                drop(h);
            }
            if let Ok(mut g) = self.shared.lock() {
                g.bands = [0.0; BANDS];
                g.live_at = None;
            }
        }
    }

    impl Drop for Spectrum {
        fn drop(&mut self) {
            self.stop_worker();
        }
    }
}

#[cfg(not(target_os = "linux"))]
mod imp {
    use super::BANDS;

    pub struct Spectrum;
    impl Spectrum {
        pub fn new() -> Self {
            Self
        }
        pub fn set_active(&mut self, _active: bool) {}
        pub fn sample(&self) -> Option<[f32; BANDS]> {
            None
        }
    }
}

pub use imp::Spectrum;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fft_distinguishes_bass_from_treble_sine_waves() {
        let mut low = [0.0f32; FFT_N];
        let mut high = [0.0f32; FFT_N];
        for i in 0..FFT_N {
            let t = i as f32 / 22050.0;
            low[i] = (TAU * 180.0 * t).sin();
            high[i] = (TAU * 4800.0 * t).sin();
        }
        let low_bands = analyze_frame(&low);
        let high_bands = analyze_frame(&high);
        let low_peak = low_bands
            .iter()
            .enumerate()
            .max_by(|a, b| a.1.total_cmp(b.1))
            .unwrap()
            .0;
        let high_peak = high_bands
            .iter()
            .enumerate()
            .max_by(|a, b| a.1.total_cmp(b.1))
            .unwrap()
            .0;
        assert!(
            low_peak < 10,
            "expected bass peak in lower bands, got {low_peak}"
        );
        assert!(
            high_peak > 20,
            "expected treble peak in upper bands, got {high_peak}"
        );
    }
}
