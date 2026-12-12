//! Exclusive PCM format order. No COM — safe to unit-test without opening a device.

/// 24-bit PCM packed into the high 24 bits of a 32-bit container (WASAPI exclusive).
/// Scaling by 2^23 (not 2^23-1) makes a 24-bit source round-trip bit-exactly.
pub fn pack_pcm24_left(sample: f32) -> i32 {
    let v = (sample.clamp(-1.0, 1.0) * 8_388_608.0)
        .round()
        .clamp(-8_388_608.0, 8_388_607.0) as i32;
    v << 8
}

pub fn plausible_pcm_rate(sr: u32) -> bool {
    (8_000..=384_000).contains(&sr)
}

/// 100-ns units for an exclusive period of `frames` at `sample_rate`.
pub fn aligned_period_hns(frames: u32, sample_rate: u32) -> i64 {
    let rate = i64::from(sample_rate.max(1));
    i64::from(frames) * 10_000_000 / rate
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExclusiveLayout {
    /// 24 valid bits, left-aligned in a 32-bit stereo container.
    Pcm24In32,
    Float32,
    /// Full 32-bit PCM. Some USB DACs (PHA-3 on the inbox USB Audio 2 driver)
    /// accept this and reject both 24-in-32 and float.
    Pcm32,
    Pcm16,
}

impl ExclusiveLayout {
    pub fn label(self) -> &'static str {
        match self {
            Self::Pcm24In32 => "24-bit",
            Self::Float32 => "float32",
            Self::Pcm32 => "32-bit",
            Self::Pcm16 => "16-bit",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExclusiveCandidate {
    pub sample_rate: u32,
    pub layout: ExclusiveLayout,
}

fn push_rate(out: &mut Vec<ExclusiveCandidate>, sample_rate: u32) {
    out.push(ExclusiveCandidate {
        sample_rate,
        layout: ExclusiveLayout::Pcm24In32,
    });
    out.push(ExclusiveCandidate {
        sample_rate,
        layout: ExclusiveLayout::Float32,
    });
    out.push(ExclusiveCandidate {
        sample_rate,
        layout: ExclusiveLayout::Pcm32,
    });
    out.push(ExclusiveCandidate {
        sample_rate,
        layout: ExclusiveLayout::Pcm16,
    });
}

/// Integer PCM at the file rate, then float, then 16-bit.
/// The same order is repeated at the mix rate when that rate differs.
/// Bluetooth endpoints often accept only 16-bit at the mix rate.
/// The shared-mode path is the caller's next step when this list is empty or rejected.
pub fn exclusive_pcm_plan(native_rate: u32, mix_rate: u32) -> Vec<ExclusiveCandidate> {
    let mut out = Vec::new();
    if plausible_pcm_rate(native_rate) {
        push_rate(&mut out, native_rate);
    }
    if plausible_pcm_rate(mix_rate) && mix_rate != native_rate {
        push_rate(&mut out, mix_rate);
    }
    out
}

pub fn exclusive_blocks_hotplug(dsd_direct: bool, pcm_exclusive: bool) -> bool {
    dsd_direct || pcm_exclusive
}

/// Gapless prime rate. Native only while exclusive PCM is already open.
/// A shared fallback keeps priming at the open device rate.
pub fn prime_target_rate(
    prefer_exclusive: bool,
    pcm_exclusive: bool,
    pcm_sr: u32,
    native_rate: u32,
) -> u32 {
    if prefer_exclusive && pcm_exclusive && plausible_pcm_rate(native_rate) {
        native_rate
    } else {
        pcm_sr.max(1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plan_prefers_integer_at_file_rate_then_float_at_mix() {
        let plan = exclusive_pcm_plan(44_100, 48_000);
        assert_eq!(
            plan,
            vec![
                ExclusiveCandidate {
                    sample_rate: 44_100,
                    layout: ExclusiveLayout::Pcm24In32,
                },
                ExclusiveCandidate {
                    sample_rate: 44_100,
                    layout: ExclusiveLayout::Float32,
                },
                ExclusiveCandidate {
                    sample_rate: 44_100,
                    layout: ExclusiveLayout::Pcm32,
                },
                ExclusiveCandidate {
                    sample_rate: 44_100,
                    layout: ExclusiveLayout::Pcm16,
                },
                ExclusiveCandidate {
                    sample_rate: 48_000,
                    layout: ExclusiveLayout::Pcm24In32,
                },
                ExclusiveCandidate {
                    sample_rate: 48_000,
                    layout: ExclusiveLayout::Float32,
                },
                ExclusiveCandidate {
                    sample_rate: 48_000,
                    layout: ExclusiveLayout::Pcm32,
                },
                ExclusiveCandidate {
                    sample_rate: 48_000,
                    layout: ExclusiveLayout::Pcm16,
                },
            ]
        );
    }

    #[test]
    fn same_rate_does_not_repeat_float() {
        let plan = exclusive_pcm_plan(48_000, 48_000);
        assert_eq!(plan.len(), 4);
        assert!(plan.iter().all(|c| c.sample_rate == 48_000));
    }

    #[test]
    fn dsd_rate_is_not_a_pcm_candidate() {
        let plan = exclusive_pcm_plan(2_822_400, 48_000);
        assert_eq!(plan.len(), 4);
        assert!(plan.iter().all(|c| c.sample_rate == 48_000));
        assert_eq!(plan.last().map(|c| c.layout), Some(ExclusiveLayout::Pcm16));
    }

    #[test]
    fn mix_rate_fallback_includes_pcm16() {
        let plan = exclusive_pcm_plan(0, 48_000);
        assert_eq!(
            plan,
            vec![
                ExclusiveCandidate {
                    sample_rate: 48_000,
                    layout: ExclusiveLayout::Pcm24In32,
                },
                ExclusiveCandidate {
                    sample_rate: 48_000,
                    layout: ExclusiveLayout::Float32,
                },
                ExclusiveCandidate {
                    sample_rate: 48_000,
                    layout: ExclusiveLayout::Pcm32,
                },
                ExclusiveCandidate {
                    sample_rate: 48_000,
                    layout: ExclusiveLayout::Pcm16,
                },
            ]
        );
    }

    #[test]
    fn unknown_rates_yield_no_exclusive_attempt() {
        assert!(exclusive_pcm_plan(0, 0).is_empty());
    }

    #[test]
    fn aligned_10ms_at_48k_is_100_000_hns() {
        assert_eq!(aligned_period_hns(480, 48_000), 100_000);
    }

    #[test]
    fn pcm24_is_left_aligned() {
        assert_eq!(pack_pcm24_left(0.0), 0);
        assert_eq!(pack_pcm24_left(1.0), 0x7fff_ff00);
        assert_eq!(pack_pcm24_left(-1.0), i32::MIN);
    }

    #[test]
    fn hotplug_waits_during_exclusive_or_dop() {
        assert!(exclusive_blocks_hotplug(true, false));
        assert!(exclusive_blocks_hotplug(false, true));
        assert!(!exclusive_blocks_hotplug(false, false));
    }

    #[test]
    fn prime_uses_native_rate_only_while_exclusive_is_open() {
        assert_eq!(prime_target_rate(true, true, 48_000, 44_100), 44_100);
        assert_eq!(prime_target_rate(true, false, 48_000, 44_100), 48_000);
        assert_eq!(prime_target_rate(false, false, 48_000, 44_100), 48_000);
        assert_eq!(prime_target_rate(true, true, 48_000, 2_822_400), 48_000);
    }
}
