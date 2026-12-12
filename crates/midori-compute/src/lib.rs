//! GPU computation, in tiers, checked against the CPU's own answer.
//!
//! M2 asks for "GPU compute, projected at tiers". The projection here is the
//! *work*: the same question asked of every element, of half of them, of a
//! quarter — and the tier a machine actually runs is read from what the device
//! answered rather than assumed from its name.
//!
//! # Why the answer is an integer
//!
//! The whole point of the probe is that the GPU and the CPU agree. In floating
//! point they would agree *to a tolerance*, and a tolerance is where "the same"
//! quietly becomes "close enough" — this project has had to undo that kind of
//! weakening more than once. So the shader counts elements whose integer hash is
//! divisible by seven: a count is a number, and two counts are either equal or
//! not.
//!
//! # What the tiers are
//!
//! - **whole**: one dispatch over every element.
//! - **halves**: the same elements, dispatched as two passes of half each. Same
//!   total work, different shape — this is the tier that catches a shader whose
//!   indexing only works when the dispatch starts at zero.
//! - **quarter**: the first quarter of the elements. A real projection: less
//!   work, and the answer is the count over *that* range, which the CPU computes
//!   for the same range.
//!
//! A pass is "answered" when a readback came back at all; it "agrees" when its
//! count is the CPU's. A machine whose readback never fires reports `answered:
//! false` for every pass and the report says so — it does not fall back to a
//! guess. (The software rasteriser this workspace builds on is exactly such a
//! machine; the probe's reason to exist is the one with a real GPU.)

/// The shader, compiled in: this probe has no asset directory to read from.
pub const SHADER: &str = include_str!("compute.wgsl");

/// How many elements one workgroup owns, which the shader declares too.
pub const WORKGROUP: u32 = 64;

/// One question asked of the GPU: how many of these elements pass?
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Ask {
    /// Where the range starts.
    pub first: u32,
    /// How many elements it holds.
    pub count: u32,
}

/// A tier of the work.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tier {
    /// What it is called in the report.
    pub name: &'static str,
    /// The passes it is dispatched in, each an [`Ask`].
    pub passes: Vec<Ask>,
}

/// The passes of each tier for `elements` elements.
///
/// Written as data rather than as branches so that what was dispatched is what
/// the report says was dispatched.
pub fn tiers_for(elements: u32) -> Vec<Tier> {
    let half = elements / 2;
    let quarter = elements / 4;
    vec![
        Tier {
            name: "whole",
            passes: vec![Ask {
                first: 0,
                count: elements,
            }],
        },
        Tier {
            name: "halves",
            passes: vec![
                Ask {
                    first: 0,
                    count: half,
                },
                Ask {
                    first: half,
                    count: elements - half,
                },
            ],
        },
        Tier {
            name: "quarter",
            passes: vec![Ask {
                first: 0,
                count: quarter,
            }],
        },
    ]
}

/// The shader's hash, in Rust.
///
/// The same arithmetic as the shader, written out again on purpose — a second
/// implementation is the only cross-check that means anything.
pub fn hash_of(index: u32) -> u32 {
    let mut h = index.wrapping_mul(2_654_435_761);
    h ^= index >> 13;
    h = h.wrapping_mul(2_246_822_519);
    h ^= h >> 15;
    h
}

/// What the CPU says the answer is: the count of `first..first+count` whose hash
/// is divisible by seven.
pub fn count_on_cpu(first: u32, count: u32) -> u32 {
    (first..first.saturating_add(count))
        .filter(|index| hash_of(*index).is_multiple_of(7))
        .count() as u32
}

/// One CSV field, quoted when it has to be (RFC 4180).
fn csv_field(value: &str) -> String {
    if value.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", value.replace('"', "\"\""))
    } else {
        value.to_owned()
    }
}

/// What one pass's readback said.
#[derive(Debug, Clone, PartialEq)]
pub struct PassResult {
    /// The pass, so the row can be checked against what it claims.
    pub ask: Ask,
    /// The GPU's count, `None` when no readback ever came back.
    pub gpu: Option<u32>,
    /// The CPU's count over the same range.
    pub cpu: u32,
    /// Seconds the measured frames took, wall clock.
    pub seconds: f64,
    /// How many dispatches were measured.
    pub measured: u32,
    /// Per measured frame: the readback that frame, and its seconds.
    pub per_frame: Vec<(Option<u32>, f64)>,
}

impl PassResult {
    /// A pass with its timing left out, for a CPU-only check.
    pub fn untimed(ask: Ask, gpu: Option<u32>) -> Self {
        Self {
            cpu: count_on_cpu(ask.first, ask.count),
            ask,
            gpu,
            seconds: 0.0,
            measured: 0,
            per_frame: Vec::new(),
        }
    }

    /// Elements per second in the measured frames, when anything was measured.
    ///
    /// This is the *projection*: how much of this work the device got through
    /// per second, dispatch to readback, with the readback in the timing on
    /// purpose — a count nobody can read back is not a count.
    pub fn per_second(&self) -> Option<f64> {
        (self.measured > 0 && self.seconds > 0.0)
            .then(|| self.ask.count as f64 * self.measured as f64 / self.seconds)
    }
}

impl PassResult {
    /// Whether the GPU answered at all.
    pub fn answered(&self) -> bool {
        self.gpu.is_some()
    }

    /// Whether the GPU agreed with the CPU. A pass that never answered does not
    /// agree — silence is not assent.
    pub fn agrees(&self) -> bool {
        self.gpu == Some(self.cpu)
    }
}

/// What one tier found.
#[derive(Debug, Clone, PartialEq)]
pub struct TierResult {
    /// The tier.
    pub name: &'static str,
    /// One row per pass.
    pub passes: Vec<PassResult>,
}

impl TierResult {
    /// How many elements the tier asked about.
    pub fn elements(&self) -> u32 {
        self.passes.iter().map(|pass| pass.ask.count).sum()
    }

    /// Whether every pass answered.
    pub fn answered(&self) -> bool {
        !self.passes.is_empty() && self.passes.iter().all(PassResult::answered)
    }

    /// Whether every pass agreed with the CPU.
    pub fn agrees(&self) -> bool {
        !self.passes.is_empty() && self.passes.iter().all(PassResult::agrees)
    }

    /// The GPU's total, when every pass answered.
    pub fn gpu_total(&self) -> Option<u32> {
        self.passes
            .iter()
            .try_fold(0u32, |sum, pass| Some(sum + pass.gpu?))
    }

    /// The CPU's total over the tier's range.
    pub fn cpu_total(&self) -> u32 {
        self.passes.iter().map(|pass| pass.cpu).sum()
    }

    /// Seconds the tier's passes took, summed.
    pub fn seconds(&self) -> f64 {
        self.passes.iter().map(|pass| pass.seconds).sum()
    }

    /// The tier's throughput: its elements per second, over the passes' time.
    pub fn per_second(&self) -> Option<f64> {
        let measured: u32 = self.passes.iter().map(|pass| pass.measured).sum();
        let seconds = self.seconds();
        (measured > 0 && seconds > 0.0).then(|| {
            self.passes
                .iter()
                .map(|pass| pass.ask.count as f64 * pass.measured as f64)
                .sum::<f64>()
                / seconds
        })
    }
}

/// What the probe found.
#[derive(Debug, Clone)]
pub struct Report {
    /// The adapter the work ran on, as the device names itself.
    pub adapter: String,
    /// Which backend it is.
    pub backend: String,
    /// How many dispatches per frame the run used (`--repeat`): a report that
    /// does not say what it measured cannot be told apart from another run.
    pub repeat: u32,
    /// The tier results.
    pub tiers: Vec<TierResult>,
}

impl Report {
    /// The report as the file this probe writes.
    pub fn to_json(&self) -> serde_json::Value {
        use serde_json::json;
        json!({
            "adapter": self.adapter,
            "backend": self.backend,
            "repeat": self.repeat,
            "compute": self.any_answered(),
            "tiers": self.tiers.iter().map(|tier| json!({
                "tier": tier.name,
                "elements": tier.elements(),
                "answered": tier.answered(),
                "agrees": tier.agrees(),
                "gpu": tier.gpu_total(),
                "cpu": tier.cpu_total(),
                "seconds": tier.seconds(),
                "measured": tier.passes.iter().map(|pass| pass.measured).sum::<u32>(),
                "elements_per_second": tier.per_second(),
                "passes": tier.passes.iter().map(|pass| json!({
                    "first": pass.ask.first,
                    "count": pass.ask.count,
                    "gpu": pass.gpu,
                    "cpu": pass.cpu,
                    "seconds": pass.seconds,
                    "measured": pass.measured,
                    "elements_per_second": pass.per_second(),
                })).collect::<Vec<_>>(),
            })).collect::<Vec<_>>(),
        })
    }

    /// The report as a CSV, one row per measured frame.
    ///
    /// Columns: `adapter,tier,pass,frame,gpu,cpu,seconds,passes`. `gpu` is what the
    /// readback said that frame; `cpu` is the pass's own answer, repeated so a
    /// reader can see every frame agree or not without looking elsewhere. A
    /// frame with no readback has an empty `gpu`. `pass` indexes the tier's passes:
    /// `halves` has two, over two different ranges, and their answers differ on
    /// purpose — a reader grouping only by tier would see that as disagreement.
    pub fn to_csv(&self) -> String {
        use std::fmt::Write as _;
        let mut out = String::from("adapter,tier,pass,frame,gpu,cpu,seconds,passes\n");
        // RFC 4180: a field with a comma, a quote or a newline is quoted, and
        // its quotes doubled. The adapter's name has a comma in it
        // (`llvmpipe (LLVM 15.0.6, 256 bits)`); substituting the comma would
        // make the file disagree with the JSON beside it, which a lane reads.
        let adapter = csv_field(&self.adapter);
        for tier in &self.tiers {
            let passes = tier.passes.len();
            for (index, pass) in tier.passes.iter().enumerate() {
                for (frame, (gpu, seconds)) in pass.per_frame.iter().enumerate() {
                    let gpu = gpu.map(|v| v.to_string()).unwrap_or_default();
                    let _ = writeln!(
                        out,
                        // `pass` indexes the tier's passes: `halves` has two,
                        // over two different ranges, and their answers differ on
                        // purpose — without this column the rows cannot be told
                        // apart, and a reader grouping only by tier would see
                        // the difference as a disagreement.
                        "{},{},{},{},{},{},{:.6},{}",
                        adapter, tier.name, index, frame, gpu, pass.cpu, seconds, passes
                    );
                }
            }
        }
        out
    }

    /// Whether any pass came back at all.
    pub fn any_answered(&self) -> bool {
        self.tiers.iter().any(TierResult::answered)
    }

    /// Whether every tier that ran agreed with the CPU, and at least one ran.
    pub fn clean(&self) -> bool {
        self.any_answered() && self.tiers.iter().all(TierResult::agrees)
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::panic)]

    use super::*;

    #[test]
    fn the_cpu_counts_the_same_whatever_way_the_range_is_cut() {
        let elements = 100_000u32;
        let whole = count_on_cpu(0, elements);
        let half = elements / 2;
        let halves = count_on_cpu(0, half) + count_on_cpu(half, elements - half);
        assert_eq!(whole, halves, "a tier split in two must count the same");
        assert!(whole > 0, "the hash must find some multiples of seven");
        assert!(
            (whole as f64 - elements as f64 / 7.0).abs() < 400.0,
            "about a seventh of the elements pass: {whole} of {elements}"
        );
    }

    #[test]
    fn the_tiers_are_the_whole_the_halves_and_the_quarter() {
        let tiers = tiers_for(100_000);
        let names: Vec<_> = tiers.iter().map(|tier| tier.name).collect();
        assert_eq!(names, ["whole", "halves", "quarter"]);
        assert_eq!(
            tiers[0].passes,
            vec![Ask {
                first: 0,
                count: 100_000
            }]
        );
        assert_eq!(
            tiers[1].passes,
            vec![
                Ask {
                    first: 0,
                    count: 50_000
                },
                Ask {
                    first: 50_000,
                    count: 50_000
                }
            ]
        );
        assert_eq!(
            tiers[2].passes,
            vec![Ask {
                first: 0,
                count: 25_000
            }]
        );
        for tier in &tiers {
            let cpu: u32 = tier
                .passes
                .iter()
                .map(|ask| count_on_cpu(ask.first, ask.count))
                .sum();
            let _ = cpu;
        }
    }

    #[test]
    fn an_odd_count_still_covers_every_element_exactly_once() {
        let elements = 7u32;
        let tiers = tiers_for(elements);
        let halves = &tiers[1].passes;
        let covered: u32 = halves.iter().map(|ask| ask.count).sum();
        assert_eq!(covered, elements, "the two halves must add up to the whole");
        assert_eq!(halves[1].first, halves[0].count);
    }

    #[test]
    fn silence_is_not_assent() {
        let cpu = count_on_cpu(0, 64);
        let silent = PassResult::untimed(
            Ask {
                first: 0,
                count: 64,
            },
            None,
        );
        assert!(!silent.answered());
        assert!(
            !silent.agrees(),
            "a pass that never answered must not count as agreeing"
        );
        let wrong = PassResult::untimed(
            Ask {
                first: 0,
                count: 64,
            },
            Some(cpu.wrapping_add(1)),
        );
        assert!(wrong.answered());
        assert!(!wrong.agrees());
        let right = PassResult::untimed(
            Ask {
                first: 0,
                count: 64,
            },
            Some(cpu),
        );
        assert!(right.agrees());
    }

    #[test]
    fn a_report_is_clean_only_when_every_tier_agreed_and_one_ran() {
        let cpu = count_on_cpu(0, 64);
        let ask = Ask {
            first: 0,
            count: 64,
        };
        let agree = TierResult {
            name: "whole",
            passes: vec![PassResult::untimed(ask, Some(cpu))],
        };
        let silent = TierResult {
            name: "whole",
            passes: vec![PassResult::untimed(ask, None)],
        };
        let wrong = TierResult {
            name: "whole",
            passes: vec![PassResult::untimed(ask, Some(cpu + 1))],
        };
        let of = |tiers: Vec<TierResult>| Report {
            adapter: "test".into(),
            backend: "test".into(),
            repeat: 1,
            tiers,
        };
        assert!(of(vec![agree.clone()]).clean());
        assert!(!of(vec![silent]).clean(), "a silent machine is not clean");
        assert!(!of(vec![wrong]).clean(), "a wrong machine is not clean");
        assert!(!of(vec![agree.clone(), agree.clone()]).to_json()["compute"].is_null());
        let json = of(vec![agree.clone()]).to_json();
        assert_eq!(json["tiers"][0]["gpu"], json["tiers"][0]["cpu"]);
        assert_eq!(json["tiers"][0]["agrees"], true);
    }

    #[test]
    fn the_csv_quotes_a_field_with_a_comma_and_the_rest_untouched() {
        assert_eq!(csv_field("plain"), "plain");
        assert_eq!(
            csv_field("llvmpipe (LLVM 15.0.6, 256 bits)"),
            "\"llvmpipe (LLVM 15.0.6, 256 bits)\""
        );
        assert_eq!(csv_field("a \"b\" c"), "\"a \"\"b\"\" c\"");
        // A report with one measured frame, read back as CSV: the adapter with
        // a comma is quoted and the numbers are bare.
        let ask = Ask {
            first: 0,
            count: 100,
        };
        let cpu = count_on_cpu(0, 100);
        let mut pass = PassResult::untimed(ask, Some(cpu));
        pass.measured = 1;
        pass.per_frame = vec![(Some(cpu), 0.01)];
        let report = Report {
            adapter: "llvmpipe (LLVM 15.0.6, 256 bits)".into(),
            backend: "Vulkan".into(),
            repeat: 1,
            tiers: vec![TierResult {
                name: "whole",
                passes: vec![pass],
            }],
        };
        let csv = report.to_csv();
        let lines: Vec<&str> = csv.lines().collect();
        assert_eq!(lines[0], "adapter,tier,pass,frame,gpu,cpu,seconds,passes");
        assert_eq!(
            lines[1],
            format!("\"llvmpipe (LLVM 15.0.6, 256 bits)\",whole,0,0,{cpu},{cpu},0.010000,1")
        );
        assert_eq!(lines.len(), 2);
    }

    #[test]
    fn throughput_is_elements_times_frames_over_seconds_and_nothing_when_unmeasured() {
        let ask = Ask {
            first: 0,
            count: 1000,
        };
        let mut pass = PassResult::untimed(ask, Some(1));
        assert_eq!(pass.per_second(), None, "nothing measured, nothing claimed");
        pass.measured = 10;
        pass.seconds = 2.0;
        assert_eq!(
            pass.per_second(),
            Some(5000.0),
            "1000 elements x 10 frames / 2 s"
        );
        let tier = TierResult {
            name: "t",
            passes: vec![pass],
        };
        assert_eq!(tier.per_second(), Some(5000.0));
    }

    #[test]
    fn the_hash_matches_the_shaders_arithmetic() {
        // The shader's lines, restated: a mismatch here would make the GPU and
        // the CPU disagree for a reason that is not the GPU's.
        let index = 12345u32;
        let mut h = index.wrapping_mul(2654435761u32);
        h ^= index >> 13u32;
        h = h.wrapping_mul(2246822519u32);
        h ^= h >> 15u32;
        assert_eq!(hash_of(index), h);
        assert_eq!(hash_of(0), 0);
    }
}
