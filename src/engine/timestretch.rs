//! Real-time stereo WSOLA time-stretch (tempo change, pitch preserved).
//!
//! Used by the output callback when `playback_rate != 1`. At 1.0× the caller
//! bypasses this path for zero extra latency.

/// Streaming WSOLA state for interleaved stereo f32.
#[derive(Clone, Debug)]
pub struct WsolaStretch {
    rate: f32,
    /// Leftover interleaved output not yet consumed by the callback.
    pending: Vec<f32>,
    /// Previous grain (interleaved) for similarity search / OLA.
    prev_grain: Vec<f32>,
    grain_frames: usize,
    search_frames: usize,
}

impl Default for WsolaStretch {
    fn default() -> Self {
        Self::new(1.0)
    }
}

impl WsolaStretch {
    pub fn new(rate: f32) -> Self {
        Self {
            rate: rate.clamp(0.25, 3.0),
            pending: Vec::new(),
            prev_grain: Vec::new(),
            grain_frames: 1024,
            search_frames: 128,
        }
    }

    pub fn set_rate(&mut self, rate: f32) {
        let r = rate.clamp(0.25, 3.0);
        if (r - self.rate).abs() > 0.001 {
            self.rate = r;
            self.pending.clear();
            self.prev_grain.clear();
        }
    }

    pub fn reset(&mut self) {
        self.pending.clear();
        self.prev_grain.clear();
    }

    /// Fill interleaved stereo `out` (len = frames*2) from `samples`, advancing `cursor`
    /// (sample index, even). Returns whether the source was exhausted.
    pub fn fill(
        &mut self,
        samples: &[f32],
        cursor: &mut usize,
        out: &mut [f32],
    ) -> bool {
        let mut finished = false;
        let mut o = 0usize;
        while o + 1 < out.len() {
            if self.pending.len() >= 2 {
                out[o] = self.pending[0];
                out[o + 1] = self.pending[1];
                self.pending.drain(0..2);
                o += 2;
                continue;
            }
            if finished || *cursor + 1 >= samples.len() {
                out[o] = 0.0;
                out[o + 1] = 0.0;
                o += 2;
                finished = true;
                continue;
            }
            finished = self.synthesize_grain(samples, cursor);
        }
        finished
    }

    fn synthesize_grain(&mut self, samples: &[f32], cursor: &mut usize) -> bool {
        let frames_total = samples.len() / 2;
        let cur_frame = (*cursor / 2).min(frames_total.saturating_sub(1));
        let grain = self.grain_frames;
        let search = self.search_frames;
        let rate = self.rate;

        // Nominal input hop (source frames consumed per grain).
        let hop_out = (grain / 4).max(64); // 25% hop → ~75% overlap
        let hop_in = ((hop_out as f32) * rate).round().max(1.0) as usize;

        // Similarity search around the expected start (WSOLA).
        let mut best = cur_frame;
        if !self.prev_grain.is_empty() && frames_total > grain + search {
            let search_start = cur_frame.saturating_sub(search);
            let search_end = (cur_frame + search)
                .min(frames_total.saturating_sub(grain));
            if search_end > search_start {
                let mut best_corr = f32::NEG_INFINITY;
                // Step by 2 frames to keep the callback light.
                let mut s = search_start;
                while s <= search_end {
                    let corr = cross_corr_overlap(samples, s, &self.prev_grain, hop_out);
                    if corr > best_corr {
                        best_corr = corr;
                        best = s;
                    }
                    s += 2;
                }
            }
        }

        if best + grain > frames_total {
            // Not enough source left — copy what remains and finish.
            let remain = frames_total.saturating_sub(best);
            if remain == 0 {
                *cursor = samples.len().saturating_sub(2);
                return true;
            }
            for f in 0..remain {
                let i = (best + f) * 2;
                self.pending.push(samples[i]);
                self.pending.push(samples[i + 1]);
            }
            *cursor = samples.len().saturating_sub(2);
            self.prev_grain.clear();
            return true;
        }

        // Extract grain with Hann window and OLA against previous overlap.
        let mut grain_buf = vec![0.0f32; grain * 2];
        for f in 0..grain {
            let w = hann(f, grain);
            let i = (best + f) * 2;
            grain_buf[f * 2] = samples[i] * w;
            grain_buf[f * 2 + 1] = samples[i + 1] * w;
        }

        let emit = hop_out.min(grain);
        if !self.prev_grain.is_empty() {
            let overlap = emit.min(self.prev_grain.len() / 2);
            // Crossfade the start of this grain with the tail of the previous one.
            let prev_frames = self.prev_grain.len() / 2;
            let prev_off = prev_frames.saturating_sub(overlap);
            for f in 0..overlap {
                let t = (f as f32 + 1.0) / (overlap as f32 + 1.0);
                let pi = (prev_off + f) * 2;
                let gi = f * 2;
                if pi + 1 < self.prev_grain.len() {
                    grain_buf[gi] =
                        self.prev_grain[pi] * (1.0 - t) + grain_buf[gi] * t;
                    grain_buf[gi + 1] =
                        self.prev_grain[pi + 1] * (1.0 - t) + grain_buf[gi + 1] * t;
                }
            }
        }
        self.pending.extend_from_slice(&grain_buf[..emit * 2]);
        self.prev_grain = grain_buf;
        // Advance source by rate-scaled hop from the *nominal* position (not best),
        // so tempo tracks the requested rate even when WSOLA snaps locally.
        let next = cur_frame.saturating_add(hop_in);
        if next + 1 >= frames_total {
            *cursor = samples.len().saturating_sub(2);
            return true;
        }
        *cursor = next * 2;
        false
    }
}

fn hann(i: usize, n: usize) -> f32 {
    if n <= 1 {
        return 1.0;
    }
    0.5 - 0.5 * (std::f32::consts::TAU * i as f32 / (n - 1) as f32).cos()
}

/// Correlate the end of `prev` (overlap region) with source at `start_frame`.
fn cross_corr_overlap(samples: &[f32], start_frame: usize, prev: &[f32], overlap: usize) -> f32 {
    let prev_frames = prev.len() / 2;
    if prev_frames == 0 || overlap == 0 {
        return 0.0;
    }
    let ov = overlap.min(prev_frames).min(256);
    let prev_off = prev_frames - ov;
    let mut acc = 0.0f32;
    for f in 0..ov {
        let si = (start_frame + f) * 2;
        let pi = (prev_off + f) * 2;
        if si + 1 >= samples.len() || pi + 1 >= prev.len() {
            break;
        }
        acc += samples[si] * prev[pi] + samples[si + 1] * prev[pi + 1];
    }
    acc
}
