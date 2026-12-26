//! Polling rate test module

use super::{InputSource, KeyboardTest, ResultStatus, TestResult};
use crate::keyboard::{KeyEvent, KeyEventType, Link};
use crate::utils::MinMaxExt;
use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// Test for measuring keyboard polling rate
pub struct PollingRateTest {
    /// Test duration
    duration: Duration,
    /// Sample window for windowed average (in microseconds)
    sample_window_us: u64,
    /// Start time of the test
    start_time: Option<Instant>,
    /// Recorded intervals between key presses (in microseconds), for the
    /// key-rate statistics
    intervals_us: Vec<u64>,
    /// Latest gaps between key events of any kind (presses and releases),
    /// for the report-interval estimate (see
    /// [`PollingRateTest::estimated_poll_interval_us`])
    report_gaps_us: VecDeque<u64>,
    /// Sum and number of the gaps between key presses under [`PAUSE_US`],
    /// for the average key rate
    press_gaps: (u64, u32),
    /// Last press timestamp
    last_event: Option<Instant>,
    /// When the latest report arrived: events that follow it at once belong
    /// to it (see [`SAME_REPORT_US`])
    last_report: Option<Instant>,
    /// Number of events recorded
    event_count: u64,
    /// Minimum interval seen
    min_interval_us: Option<u64>,
    /// Maximum interval seen
    max_interval_us: Option<u64>,
    /// Whether event timestamps come from the device (needed for the estimate)
    precise_timestamps: bool,
    /// Whether the source reports releases; without them fast taps after a
    /// pause can be taken for autorepeat, so counts are approximate
    real_releases: bool,
    /// How the keyboard is connected, which decides what its report interval
    /// means
    link: Link,
}

impl PollingRateTest {
    pub fn new(duration_secs: u64, sample_window_ms: u64) -> Self {
        Self {
            duration: Duration::from_secs(duration_secs),
            sample_window_us: sample_window_ms * 1000,
            start_time: None,
            intervals_us: Vec::with_capacity(10000),
            report_gaps_us: VecDeque::new(),
            press_gaps: (0, 0),
            last_event: None,
            last_report: None,
            event_count: 0,
            min_interval_us: None,
            max_interval_us: None,
            precise_timestamps: true,
            real_releases: true,
            link: Link::Unknown,
        }
    }

    /// Tell the test where events come from. The poll-rate estimate needs
    /// device (kernel) timestamps; terminal input is stamped when it is read.
    pub fn set_input_source(&mut self, source: InputSource) {
        self.precise_timestamps = source.has_precise_timestamps();
        self.real_releases = source.has_release_events();
    }

    /// Tell the test how the keyboard is connected. Only USB has a polling
    /// rate; elsewhere the interval between reports means something else.
    pub fn set_link(&mut self, link: Link) {
        self.link = link;
    }

    /// Change the test duration (used for the progress display).
    pub fn set_duration_secs(&mut self, duration_secs: u64) {
        self.duration = Duration::from_secs(duration_secs);
    }

    /// The test duration in seconds.
    pub fn duration_secs(&self) -> u64 {
        self.duration.as_secs()
    }

    /// Whether the poll rate can be estimated with the current input source.
    pub fn poll_rate_measurable(&self) -> bool {
        self.precise_timestamps
    }

    /// Calculate average polling rate in Hz (over all samples)
    pub fn avg_rate_hz(&self) -> Option<f64> {
        if self.intervals_us.is_empty() {
            return None;
        }
        let avg_us: f64 =
            self.intervals_us.iter().sum::<u64>() as f64 / self.intervals_us.len() as f64;
        if avg_us > 0.0 {
            Some(1_000_000.0 / avg_us)
        } else {
            None
        }
    }

    /// Calculate windowed average polling rate in Hz.
    ///
    /// Only considers the most recent samples that fit within
    /// `sample_window_us`. Falls back to the global average if
    /// no samples fall within the window.
    pub fn windowed_rate_hz(&self) -> Option<f64> {
        if self.intervals_us.is_empty() || self.sample_window_us == 0 {
            return self.avg_rate_hz();
        }

        // Walk backwards, summing intervals until we exceed the window
        let mut sum: u64 = 0;
        let mut count: usize = 0;
        for &interval in self.intervals_us.iter().rev() {
            if sum + interval > self.sample_window_us && count > 0 {
                break;
            }
            sum += interval;
            count += 1;
        }

        if count == 0 || sum == 0 {
            return self.avg_rate_hz();
        }

        let avg_us = sum as f64 / count as f64;
        Some(1_000_000.0 / avg_us)
    }

    /// Calculate minimum polling rate
    pub fn min_rate_hz(&self) -> Option<f64> {
        self.max_interval_us.map(|us| 1_000_000.0 / us as f64)
    }

    /// Calculate maximum polling rate
    pub fn max_rate_hz(&self) -> Option<f64> {
        self.min_interval_us.map(|us| 1_000_000.0 / us as f64)
    }

    /// Get jitter (standard deviation of intervals)
    pub fn jitter_us(&self) -> Option<f64> {
        if self.intervals_us.len() < 2 {
            return None;
        }
        let mean = self.intervals_us.iter().sum::<u64>() as f64 / self.intervals_us.len() as f64;
        let variance = self
            .intervals_us
            .iter()
            .map(|&x| {
                let diff = x as f64 - mean;
                diff * diff
            })
            .sum::<f64>()
            / self.intervals_us.len() as f64;
        Some(variance.sqrt())
    }

    /// Number of key press events recorded.
    pub fn event_count(&self) -> u64 {
        self.event_count
    }

    /// Recorded inter-press intervals in microseconds (only intervals < 100ms).
    pub fn intervals_us(&self) -> &[u64] {
        &self.intervals_us
    }

    /// Number of gaps between key events available to the report-grid
    /// estimate (it needs [`MIN_QUANTIZATION_SAMPLES`]).
    pub fn quantization_samples(&self) -> usize {
        self.report_gaps_us.len()
    }

    /// Average rate of key presses, pauses left out.
    pub fn press_rate_hz(&self) -> Option<f64> {
        let (sum_us, gaps) = self.press_gaps;
        (sum_us > 0).then(|| f64::from(gaps) * 1_000_000.0 / sum_us as f64)
    }

    /// Estimate the interval at which the keyboard's events arrive, from
    /// timestamp quantization.
    ///
    /// A keyboard that reports on a fixed beat (a USB poll, a Bluetooth
    /// connection event, its own key scan) can only deliver events on that
    /// beat, so the gaps between them, presses and releases alike, are (near)
    /// multiples of it. Releases count too: a key tapped with one finger is
    /// pressed only every 120-200 ms, but stays down 50-100 ms and up a
    /// similar time. It needs precise (kernel) timestamps and at least
    /// [`MIN_QUANTIZATION_SAMPLES`] gaps; returns `None` otherwise (always for
    /// terminal input), or when the events keep to no beat of 1 ms or more.
    /// See [`Self::report_timing`] for what it means on this connection.
    pub fn estimated_poll_interval_us(&self) -> Option<u64> {
        if !self.precise_timestamps {
            return None;
        }
        report_interval_us(self.report_gaps_us.iter().copied())
    }

    /// Estimated polling rate in Hz, if the keyboard's connection has one.
    pub fn estimated_poll_rate_hz(&self) -> Option<f64> {
        self.estimated_poll_interval_us()
            .and_then(|us| polling_rate_hz(self.link, us))
    }

    /// The report interval in words that fit the connection. `None` until
    /// there are enough gaps, and always for terminal input.
    pub fn report_timing(&self) -> Option<ReportTiming> {
        let samples = self.report_gaps_us.len();
        (self.precise_timestamps && samples >= MIN_QUANTIZATION_SAMPLES)
            .then(|| describe_timing(self.link, self.estimated_poll_interval_us(), samples))
    }

    /// Get test progress (0.0 to 1.0): the configured duration since the
    /// first press, and with kernel timestamps also enough gaps for the
    /// poll-rate estimate (100% while it still needs taps would contradict it).
    pub fn progress(&self) -> f64 {
        let time = match self.start_time {
            Some(start) => {
                let elapsed = start.elapsed();
                (elapsed.as_secs_f64() / self.duration.as_secs_f64()).min(1.0)
            }
            None => 0.0,
        };
        if self.precise_timestamps {
            let samples =
                (self.report_gaps_us.len() as f64 / MIN_QUANTIZATION_SAMPLES as f64).min(1.0);
            time.min(samples)
        } else {
            time
        }
    }
}

/// Minimum number of samples before quantization analysis is attempted.
pub const MIN_QUANTIZATION_SAMPLES: usize = 24;

/// How many of the latest gaps the estimate looks at. Plenty for it, and few
/// enough that a keyboard plugged in later is soon what is measured.
const MAX_GAPS: usize = 1000;

/// Events this close to a report belong to it: one USB report changing
/// several keys, or the reports a Bluetooth keyboard hands over at one
/// connection event.
const SAME_REPORT_US: u64 = 1500;

/// Pauses this long are not part of the typing the average key rate describes.
const PAUSE_US: u64 = 2_000_000;

/// The intervals (µs) the estimate looks for, longest first: whole ms (USB
/// polls every 1, 2, 4, 8 or 16 ms, and keyboards scan their keys every few
/// ms) and the multiples of 1.25 ms that Bluetooth LE uses.
fn candidate_intervals_us() -> Vec<u64> {
    let mut candidates: Vec<u64> = (1..=50u64)
        .map(|ms| ms * 1000)
        .chain((6..=40u64).map(|n| n * 1250))
        .collect();
    candidates.sort_unstable_by_key(|us| std::cmp::Reverse(*us));
    candidates.dedup();
    candidates
}

/// How far a gap may be from a multiple of `step` and still count as one:
/// timestamping jitter, but little enough for short steps that a random gap
/// mostly misses.
fn grid_tolerance_us(step_us: u64) -> u64 {
    (step_us * 3 / 20).min(400)
}

/// Whether a gap is a multiple of `step`, give or take jitter.
fn on_grid(gap_us: u64, step_us: u64) -> bool {
    let tolerance = grid_tolerance_us(step_us);
    let rem = gap_us % step_us;
    rem <= tolerance || step_us - rem <= tolerance
}

/// Whether the gaps that miss a coarser grid keep to one of `step` instead,
/// and are too many to do that by chance. (A report held up on its way moves
/// the gaps on both sides of it, so two gaps are one coincidence.)
fn keep_to_grid(gaps: &[u64], step_us: u64) -> bool {
    let hits = gaps.iter().filter(|gap| on_grid(**gap, step_us)).count();
    let chance = 2.0 * grid_tolerance_us(step_us) as f64 / step_us as f64;
    hits * 10 >= gaps.len() * 9 && chance.powf(gaps.len() as f64 / 2.0) < 1e-4
}

/// Find the interval that `gaps` (µs) are multiples of (see
/// [`PollingRateTest::estimated_poll_interval_us`]).
///
/// The longest interval that explains the gaps is the one: gaps of 30, 60
/// and 90 ms come from a Bluetooth keyboard on a 30 ms connection interval,
/// not from a 500 Hz one, although all of them are multiples of 2 ms too.
/// Reports held up on their way miss the grid, so a quarter of the gaps may.
/// Those then lie anywhere; if instead they keep to a finer grid, that one is
/// the interval, and the user's rhythm just happened to favour the coarser.
pub fn report_interval_us(gaps: impl IntoIterator<Item = u64>) -> Option<u64> {
    let gaps: Vec<u64> = gaps.into_iter().collect();
    if gaps.len() < MIN_QUANTIZATION_SAMPLES {
        return None;
    }
    let n = gaps.len() as f64;
    // Twice the real interval explains half of the gaps by chance: stay well
    // clear of that however few gaps there are
    let needed = (0.75 * n).max(0.5 * n + 1.65 * n.sqrt());
    candidate_intervals_us().into_iter().find(|&step| {
        let off: Vec<u64> = gaps
            .iter()
            .copied()
            .filter(|gap| !on_grid(*gap, step))
            .collect();
        if ((gaps.len() - off.len()) as f64) < needed {
            return false;
        }
        !(2..=8)
            .map(|parts| step / parts)
            .any(|finer| finer >= 1000 && keep_to_grid(&off, finer))
    })
}

/// The polling rate a report interval stands for, where there is one.
/// Bluetooth and built-in keyboards are not polled. On an unknown connection
/// only the intervals USB uses count: 30 ms would be Bluetooth.
fn polling_rate_hz(link: Link, interval_us: u64) -> Option<f64> {
    let polled = match link {
        Link::Usb | Link::Receiver => true,
        Link::Unknown => is_usb_interval(interval_us),
        Link::Bluetooth | Link::Internal | Link::Virtual => false,
    };
    polled.then(|| 1_000_000.0 / interval_us as f64)
}

/// USB polls every 1, 2, 4, 8 or 16 ms (Linux rounds other settings down).
fn is_usb_interval(interval_us: u64) -> bool {
    matches!(interval_us, 1000 | 2000 | 4000 | 8000 | 16_000)
}

/// A number without needless decimals: "8", "62.5", "11.25".
fn plain_number(value: f64) -> String {
    let text = format!("{value:.2}");
    text.trim_end_matches('0').trim_end_matches('.').to_string()
}

/// A polling rate for display: "125 Hz", "62.5 Hz".
pub fn rate_label(hz: f64) -> String {
    format!("{} Hz", plain_number((hz * 10.0).round() / 10.0))
}

/// What the timing of the reports says, for the Polling view and the
/// findings, which must not contradict each other.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReportTiming {
    /// Short, for the view
    pub value: String,
    /// One line, for the finding
    pub title: String,
    pub detail: String,
    /// What it means for the user; may be empty
    pub advice: &'static str,
    /// Whether the keyboard is fast for its kind
    pub fast: bool,
}

/// Put a report interval (or that none shows) into words for a connection.
fn describe_timing(link: Link, interval_us: Option<u64>, samples: usize) -> ReportTiming {
    let detail = format!("Inferred from the timing of {samples} gaps between key events.");
    let timing = |value: String, title: String, advice: &'static str| ReportTiming {
        value,
        title,
        detail: detail.clone(),
        advice,
        fast: false,
    };
    let every = interval_us.map(|us| format!("{} ms", plain_number(us as f64 / 1000.0)));

    if let Some((us, hz)) = interval_us.and_then(|us| Some((us, polling_rate_hz(link, us)?))) {
        let every = every.unwrap_or_default();
        let rate = rate_label(hz);
        let who = if link == Link::Receiver {
            "receiver"
        } else {
            "report"
        };
        return ReportTiming {
            fast: hz >= 500.0,
            ..timing(
                if link == Link::Receiver {
                    format!("{rate} ({who} reports every {every})")
                } else {
                    format!("{rate} ({who} every {every})")
                },
                format!("Keyboard reports every {every} (~{rate})"),
                if link == Link::Receiver {
                    "This is how often the computer asks the receiver; the radio link adds a \
                     little delay of its own."
                } else if !is_usb_interval(us) {
                    "USB polls every 1, 2, 4, 8 or 16 ms, so this is how often the keyboard \
                     itself looks at its keys. Fine for typing."
                } else if hz < 200.0 {
                    "125 Hz is the USB default and fine for typing; gaming keyboards usually \
                     offer 500-1000 Hz in their software. If yours is already set to that, it \
                     only looks at its keys this often."
                } else {
                    ""
                },
            )
        };
    }

    match (link, every) {
        (Link::Usb | Link::Receiver, _) => timing(
            "1000 Hz or faster (or irregular)".to_string(),
            "Reports at 1000 Hz or faster, or at irregular times".to_string(),
            "No interval of 1 ms or more shows in the timing. Faster rates cannot be told \
             apart here.",
        ),
        (Link::Bluetooth, Some(every)) => timing(
            format!("n/a on Bluetooth: events every {every}"),
            format!("Bluetooth: key events arrive every {every}"),
            "This is the connection interval, which the computer and the keyboard agree on; \
             Bluetooth has no polling rate to set. For less delay use the cable or the \
             keyboard's own USB receiver, if it has one.",
        ),
        (Link::Bluetooth, None) => timing(
            "n/a on Bluetooth: no fixed interval".to_string(),
            "Bluetooth: no fixed interval between key events".to_string(),
            "Normal: the radio link sets the timing. Bluetooth has no polling rate.",
        ),
        (Link::Internal, Some(every)) => timing(
            format!("n/a (built-in or PS/2): keys read every {every}"),
            format!("Keyboard controller reads the keys every {every}"),
            "Normal for a built-in or PS/2 keyboard, which is not on USB and has no polling \
             rate to set.",
        ),
        (Link::Internal, None) => timing(
            "n/a (built-in or PS/2)".to_string(),
            "Not applicable: a built-in or PS/2 keyboard has no polling rate".to_string(),
            "It sends every key change as it happens instead of waiting to be asked.",
        ),
        (Link::Virtual, _) => timing(
            "n/a (virtual keyboard)".to_string(),
            "Not measured: the keys come from a virtual keyboard".to_string(),
            "A remapper or a remote desktop passes the keys on in its own time. Stop it to \
             measure the keyboard itself.",
        ),
        (Link::Unknown, Some(every)) => timing(
            format!("events arrive every {every}"),
            format!("Key events arrive every {every}"),
            "Not a USB polling interval: a Bluetooth connection, or how often the keyboard \
             itself looks at its keys.",
        ),
        (Link::Unknown, None) => timing(
            "no fixed interval (1000+ Hz, built-in or Bluetooth)".to_string(),
            "No fixed report interval visible".to_string(),
            "Normal for a keyboard at 1000 Hz or more, a built-in or PS/2 one, and on \
             Bluetooth.",
        ),
    }
}

impl KeyboardTest for PollingRateTest {
    fn name(&self) -> &'static str {
        "Polling Rate Test"
    }

    fn description(&self) -> &'static str {
        "Measures keyboard polling rate by analyzing event timing"
    }

    fn process_event(&mut self, event: &KeyEvent) {
        // Every report sits on the grid. Events that arrive together say
        // nothing about its period, so only the first of them counts.
        let gap_us = self
            .last_report
            .map(|last| event.timestamp.saturating_duration_since(last).as_micros() as u64);
        if gap_us.is_none_or(|gap| gap >= SAME_REPORT_US) {
            if let Some(gap) = gap_us.filter(|gap| *gap < 100_000) {
                if self.report_gaps_us.len() == MAX_GAPS {
                    self.report_gaps_us.pop_front();
                }
                self.report_gaps_us.push_back(gap);
            }
            self.last_report = Some(event.timestamp);
        }

        // The key-rate statistics count key presses only
        if event.event_type != KeyEventType::Press {
            return;
        }

        // Start the test on first event
        if self.start_time.is_none() {
            self.start_time = Some(Instant::now());
        }

        // Record interval from last event
        if let Some(last) = self.last_event {
            let interval_us = event.timestamp.duration_since(last).as_micros() as u64;

            if interval_us < PAUSE_US {
                self.press_gaps.0 += interval_us;
                self.press_gaps.1 += 1;
            }
            // Keys pressed in a burst, for the burst rate
            if interval_us < 100_000 {
                self.intervals_us.push(interval_us);
                self.min_interval_us.update_min(interval_us);
                self.max_interval_us.update_max(interval_us);
            }
        }

        self.last_event = Some(event.timestamp);
        self.event_count += 1;
    }

    fn is_complete(&self) -> bool {
        match self.start_time {
            Some(start) => start.elapsed() >= self.duration,
            None => false,
        }
    }

    fn get_results(&self) -> Vec<TestResult> {
        // Without releases the terminal listener tells taps from autorepeat
        // by their timing alone, so fast taps after a pause can go uncounted
        let approximate = if self.real_releases {
            ""
        } else {
            " (approximate: no key releases)"
        };
        let mut results = Vec::new();

        // Tooltip: Explain what this test measures
        results.push(TestResult::hint("--- What This Measures ---", ""));
        results.push(TestResult::info(
            "Polling rate = how often",
            "keyboard sends data to PC",
        ));
        results.push(TestResult::info(
            "Higher Hz = lower latency",
            "1000Hz=1ms, 125Hz=8ms delay",
        ));
        results.push(TestResult::info(
            "Tap keys quickly; poll rate",
            "is inferred from timestamps",
        ));
        results.push(TestResult::info("", ""));

        results.push(TestResult::info(
            "Events Recorded",
            format!("{}{}", self.event_count, approximate),
        ));

        // Poll rate inferred from timestamp quantization (needs kernel timestamps)
        if !self.precise_timestamps {
            results.push(TestResult::info("Est. Poll Rate", "n/a (terminal input)"));
            results.push(TestResult::hint(
                "Terminal timestamps",
                "are read times, too coarse;",
            ));
            results.push(TestResult::hint(
                "poll rate needs",
                "evdev (Linux, sudo/input group)",
            ));
        } else if let Some(timing) = self.report_timing() {
            // A lower rate is a spec, not a fault: 125 Hz is the USB default
            // and fine for typing.
            let status = if timing.fast {
                ResultStatus::Ok
            } else {
                ResultStatus::Info
            };
            results.push(TestResult::new("Est. Poll Rate", timing.value, status));
        } else {
            results.push(TestResult::info(
                "Est. Poll Rate",
                format!(
                    "keep tapping: {} of {} key-event gaps",
                    self.report_gaps_us.len(),
                    MIN_QUANTIZATION_SAMPLES
                ),
            ));
        }

        // Windowed keystroke rate (how fast keys are arriving right now)
        let display_rate = self.windowed_rate_hz().or_else(|| self.avg_rate_hz());
        if let Some(rate) = display_rate {
            results.push(TestResult::info(
                "Burst Key Rate",
                format!("{:.1} keys/s{}", rate, approximate),
            ));
        }

        if let Some(avg) = self.press_rate_hz() {
            results.push(TestResult::info(
                "Avg Key Rate",
                format!("{:.1} keys/s{}", avg, approximate),
            ));
        }

        if let Some(min) = self.min_interval_us {
            results.push(TestResult::info(
                "Shortest Gap",
                format!("{:.2} ms", min as f64 / 1000.0),
            ));
        }

        // (How the gaps between keys are spread is in the Timing view: only
        // gaps under 100 ms are kept here)

        results.push(TestResult::info(
            "Progress",
            format!("{:.0}%", self.progress() * 100.0),
        ));

        results
    }

    fn reset(&mut self) {
        self.start_time = None;
        self.intervals_us.clear();
        self.report_gaps_us.clear();
        self.press_gaps = (0, 0);
        self.last_event = None;
        self.last_report = None;
        self.event_count = 0;
        self.min_interval_us = None;
        self.max_interval_us = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::test_helpers::{press_at, release_at, DEFAULT_KEY};

    #[test]
    fn new_test_has_no_data() {
        let test = PollingRateTest::new(10, 100);
        assert!(test.avg_rate_hz().is_none());
        assert!(test.min_rate_hz().is_none());
        assert!(test.max_rate_hz().is_none());
        assert!(test.jitter_us().is_none());
        assert_eq!(test.progress(), 0.0);
    }

    #[test]
    fn avg_rate_hz_1000hz() {
        let mut test = PollingRateTest::new(10, 100);
        // Manually set intervals of 1000us each = 1000 Hz
        test.intervals_us = vec![1000, 1000, 1000, 1000, 1000];

        let rate = test.avg_rate_hz().unwrap();
        assert!((rate - 1000.0).abs() < 0.01);
    }

    #[test]
    fn avg_rate_hz_125hz() {
        let mut test = PollingRateTest::new(10, 100);
        // 8000us intervals = 125 Hz
        test.intervals_us = vec![8000, 8000, 8000, 8000];

        let rate = test.avg_rate_hz().unwrap();
        assert!((rate - 125.0).abs() < 0.01);
    }

    #[test]
    fn min_max_rate_calculation() {
        let mut test = PollingRateTest::new(10, 100);
        test.min_interval_us = Some(500); // 2000 Hz
        test.max_interval_us = Some(2000); // 500 Hz

        let max_rate = test.max_rate_hz().unwrap();
        assert!((max_rate - 2000.0).abs() < 0.01);

        let min_rate = test.min_rate_hz().unwrap();
        assert!((min_rate - 500.0).abs() < 0.01);
    }

    #[test]
    fn jitter_calculation_uniform() {
        let mut test = PollingRateTest::new(10, 100);
        // All same intervals = 0 jitter
        test.intervals_us = vec![1000, 1000, 1000, 1000, 1000];

        let jitter = test.jitter_us().unwrap();
        assert!(jitter.abs() < 0.01);
    }

    #[test]
    fn jitter_calculation_varied() {
        let mut test = PollingRateTest::new(10, 100);
        // Varied intervals should have non-zero jitter
        test.intervals_us = vec![500, 1500, 500, 1500, 500, 1500];

        let jitter = test.jitter_us().unwrap();
        assert!(jitter > 0.0);
        // Standard deviation of [500, 1500, ...] with mean 1000 is 500
        assert!((jitter - 500.0).abs() < 1.0);
    }

    #[test]
    fn jitter_requires_two_samples() {
        let mut test = PollingRateTest::new(10, 100);
        test.intervals_us = vec![1000];
        assert!(test.jitter_us().is_none());
    }

    #[test]
    fn process_event_ignores_release() {
        let mut test = PollingRateTest::new(10, 100);
        let now = Instant::now();

        test.process_event(&release_at(DEFAULT_KEY, now));

        assert_eq!(test.event_count, 0);
        assert!(test.start_time.is_none());
    }

    #[test]
    fn process_event_starts_test() {
        let mut test = PollingRateTest::new(10, 100);
        let now = Instant::now();

        test.process_event(&press_at(DEFAULT_KEY, now, 0));

        assert!(test.start_time.is_some());
        assert_eq!(test.event_count, 1);
    }

    #[test]
    fn process_event_filters_large_intervals() {
        let mut test = PollingRateTest::new(10, 100);
        let now = Instant::now();

        // First event
        test.process_event(&press_at(DEFAULT_KEY, now, 0));

        // Simulate a long pause (200ms = 200000us) - this should be filtered
        let later = now + Duration::from_millis(200);
        test.process_event(&press_at(DEFAULT_KEY, later, 0));

        // The large interval should not be recorded
        assert!(test.intervals_us.is_empty());
    }

    #[test]
    fn reset_clears_all() {
        let mut test = PollingRateTest::new(10, 100);
        test.start_time = Some(Instant::now());
        test.intervals_us = vec![1000, 2000];
        test.event_count = 5;
        test.min_interval_us = Some(500);
        test.max_interval_us = Some(2000);

        test.reset();

        assert!(test.start_time.is_none());
        assert!(test.intervals_us.is_empty());
        assert_eq!(test.event_count, 0);
        assert!(test.min_interval_us.is_none());
        assert!(test.max_interval_us.is_none());
    }

    #[test]
    fn is_complete_before_start() {
        let test = PollingRateTest::new(10, 100);
        assert!(!test.is_complete());
    }

    #[test]
    fn test_name_and_description() {
        let test = PollingRateTest::new(10, 100);
        assert_eq!(test.name(), "Polling Rate Test");
        assert!(!test.description().is_empty());
    }

    /// Feed presses separated by the given gaps (µs), rolling over four
    /// keys as fast typing does (one key cannot be re-pressed that fast).
    fn feed_gaps(test: &mut PollingRateTest, gaps_us: &[u64]) {
        let key = |i: usize| crate::keyboard::KeyCode(30 + (i % 4) as u16);
        let mut at = Instant::now();
        test.process_event(&press_at(key(0), at, 0));
        for (i, &gap) in gaps_us.iter().enumerate() {
            at += Duration::from_micros(gap);
            test.process_event(&press_at(key(i + 1), at, gap));
        }
    }

    fn poll_row(test: &PollingRateTest) -> TestResult {
        test.get_results()
            .into_iter()
            .find(|r| r.label == "Est. Poll Rate")
            .expect("poll rate row")
    }

    /// Fast rolled typing on a 125 Hz keyboard: human gaps of 24-56 ms,
    /// each one landing on the 8 ms report grid.
    fn gaps_125hz() -> Vec<u64> {
        (0..30u64).map(|i| 8_000 * (3 + i % 4)).collect()
    }

    /// Fast typing with gaps that are not on any report grid (1000 Hz
    /// keyboard, or Bluetooth with jittery connection events).
    fn gaps_unquantized() -> Vec<u64> {
        (0..30u64).map(|i| 31_000 + (i * 7_919) % 23_000).collect()
    }

    #[test]
    fn quantized_evdev_timestamps_give_the_poll_rate() {
        let mut test = PollingRateTest::new(10, 100);
        feed_gaps(&mut test, &gaps_125hz());
        assert_eq!(test.estimated_poll_interval_us(), Some(8000));
        let row = poll_row(&test);
        assert!(row.value.starts_with("125 Hz"), "{:?}", row);
        // 125 Hz is the USB default, not a fault
        assert_eq!(row.status, ResultStatus::Info);
    }

    #[test]
    fn no_grid_is_not_claimed_as_1000hz() {
        let mut test = PollingRateTest::new(10, 100);
        feed_gaps(&mut test, &gaps_unquantized());
        assert_eq!(test.estimated_poll_interval_us(), None);
        let row = poll_row(&test);
        assert_eq!(row.status, ResultStatus::Info, "{:?}", row);
        assert!(!row.value.contains(">= 1000"), "{:?}", row);
    }

    #[test]
    fn terminal_input_reports_poll_rate_as_not_measurable() {
        for source in [
            InputSource::TerminalWithRelease,
            InputSource::TerminalPressOnly,
        ] {
            for gaps in [gaps_125hz(), gaps_unquantized()] {
                let mut test = PollingRateTest::new(10, 100);
                test.set_input_source(source);
                feed_gaps(&mut test, &gaps);
                assert!(!test.poll_rate_measurable());
                assert_eq!(test.estimated_poll_interval_us(), None);
                assert_eq!(test.estimated_poll_rate_hz(), None);
                let row = poll_row(&test);
                assert_eq!(row.status, ResultStatus::Info);
                assert!(row.value.contains("n/a"), "{:?}", row);
                assert!(!test
                    .get_results()
                    .iter()
                    .any(|r| r.status == ResultStatus::Ok));
            }
        }
    }

    #[test]
    fn evdev_input_keeps_the_estimate() {
        let mut test = PollingRateTest::new(10, 100);
        test.set_input_source(InputSource::Evdev);
        feed_gaps(&mut test, &gaps_125hz());
        assert!(test.poll_rate_measurable());
        assert_eq!(test.estimated_poll_interval_us(), Some(8000));
    }

    /// Taps of one key with one finger, ~6 per second: presses 150-190 ms
    /// apart (too far apart to count on their own), each held 60-90 ms, all
    /// on a report grid of `step_us`.
    fn one_finger_taps(step_us: u64, taps: u64) -> Vec<KeyEvent> {
        let on_grid = |us: u64| us / step_us * step_us;
        let mut at = Instant::now();
        let mut events = Vec::new();
        for i in 0..taps {
            let hold = on_grid(60_000 + (i * 7_919) % 30_000);
            let up = on_grid(90_000 + (i * 4_513) % 40_000);
            events.push(press_at(DEFAULT_KEY, at, 0));
            events.push(release_at(DEFAULT_KEY, at + Duration::from_micros(hold)));
            at += Duration::from_micros(hold + up);
        }
        events
    }

    #[test]
    fn one_finger_rapid_taps_give_the_poll_rate() {
        // The auto test's rapid-tap step: no two presses are under 100 ms
        // apart, but the holds and the gaps between taps are on the grid
        for (step, hz) in [(8_000, "125 Hz"), (4_000, "250 Hz")] {
            let mut test = PollingRateTest::new(10, 100);
            for event in one_finger_taps(step, 30) {
                test.process_event(&event);
            }
            assert!(test.intervals_us().is_empty());
            assert!(test.quantization_samples() >= MIN_QUANTIZATION_SAMPLES);
            assert_eq!(test.estimated_poll_interval_us(), Some(step));
            assert!(
                poll_row(&test).value.starts_with(hz),
                "{:?}",
                poll_row(&test)
            );
        }
    }

    #[test]
    fn bluetooth_connection_interval_is_not_a_poll_rate() {
        // A BLE keyboard on a 30 ms (or 20/10/40 ms) connection interval
        // delivers every report at a connection event: all gaps are
        // multiples of the interval, so also of 2, 4 or 8 ms
        for interval_ms in [10u64, 20, 30, 40] {
            let mut gaps: Vec<u64> = (0..40u64)
                .map(|i| interval_ms * 1000 * (1 + i % 3))
                .filter(|us| *us < 100_000)
                .collect();
            assert!(gaps.len() >= MIN_QUANTIZATION_SAMPLES);
            // A few reports held up on their way change nothing
            for late in [0, 1700, 3100, 4300] {
                gaps.push(interval_ms * 2000 + late);
                let interval = report_interval_us(gaps.iter().copied());
                assert_eq!(interval, Some(interval_ms * 1000), "{interval_ms} {late}");
            }
            // On Bluetooth that is no polling rate, nor is it taken for one
            // while the connection is not known
            for link in [Link::Bluetooth, Link::Unknown] {
                assert_eq!(polling_rate_hz(link, interval_ms * 1000), None);
            }
        }
        // A real 500 Hz grid filled by human timing is still recognised
        let gaps = (0..40u64).map(|i| 2_000 * (11 + (i * 7) % 23));
        assert_eq!(report_interval_us(gaps), Some(2_000));
    }

    #[test]
    fn a_rhythm_that_favours_a_coarser_grid_is_not_the_interval() {
        // A 125 Hz keyboard, 80 gaps of which three quarters are an even
        // number of reports: the others show the 8 ms grid
        let gaps = (0..80u64).map(|i| 8_000 * if i % 4 == 0 { 7 } else { 6 + 2 * (i % 3) });
        assert_eq!(report_interval_us(gaps), Some(8_000));
    }

    #[test]
    fn only_a_polled_connection_gets_a_polling_rate() {
        for (link, interval_us, hz) in [
            (Link::Usb, 16_000, Some(62.5)),
            (Link::Usb, 10_000, Some(100.0)),
            (Link::Receiver, 1_000, Some(1000.0)),
            (Link::Unknown, 8_000, Some(125.0)),
            (Link::Unknown, 10_000, None),
            (Link::Bluetooth, 8_000, None),
            (Link::Internal, 8_000, None),
            (Link::Virtual, 1_000, None),
        ] {
            assert_eq!(polling_rate_hz(link, interval_us), hz, "{link:?}");
        }
        assert_eq!(rate_label(62.5), "62.5 Hz");
        assert_eq!(rate_label(1_000_000.0 / 11_250.0), "88.9 Hz");
        assert_eq!(rate_label(125.0), "125 Hz");
    }

    #[test]
    fn the_average_key_rate_covers_normal_typing() {
        // 5 presses per second: every gap is over the 100 ms of a burst
        let mut test = PollingRateTest::new(10, 100);
        let t0 = Instant::now();
        for i in 0..20u64 {
            test.process_event(&press_at(
                DEFAULT_KEY,
                t0 + Duration::from_millis(i * 200),
                0,
            ));
        }
        // A pause is not typing
        test.process_event(&press_at(DEFAULT_KEY, t0 + Duration::from_secs(60), 0));
        assert!((test.press_rate_hz().unwrap() - 5.0).abs() < 0.01);
        assert!(test.intervals_us().is_empty());
        test.reset();
        assert_eq!(test.press_rate_hz(), None);
    }

    #[test]
    fn progress_waits_for_enough_samples() {
        let mut test = PollingRateTest::new(10, 100);
        test.process_event(&press_at(DEFAULT_KEY, Instant::now(), 0));
        test.start_time = Some(Instant::now() - Duration::from_secs(30));
        // The time is up, but the estimate still needs gaps
        assert_eq!(test.progress(), 0.0);
        feed_gaps(&mut test, &gaps_125hz());
        assert_eq!(test.progress(), 1.0);
    }

    #[test]
    fn duration_setter_changes_progress() {
        let mut test = PollingRateTest::new(10, 100);
        feed_gaps(&mut test, &gaps_125hz());
        test.start_time = Some(Instant::now() - Duration::from_secs(5));
        assert!((test.progress() - 0.5).abs() < 0.05);
        assert!(!test.is_complete());
        test.set_duration_secs(5);
        assert!(test.is_complete());
        assert!((test.progress() - 1.0).abs() < f64::EPSILON);
    }
}
