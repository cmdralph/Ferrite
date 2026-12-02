//! [`FrameStats`]: CPU time the window spends building each frame (from the
//! start of `BrowserWindow::render` to the end of painting, which includes
//! layout, prepaint and the display-list composite), over a sliding window.
//! Logged at debug level and printed by `ferrite --capture`, to check that
//! the UI thread stays well inside a frame budget (with many tabs open, too).

use std::collections::VecDeque;
use std::time::Duration;

/// Frames kept for the statistics.
pub const WINDOW: usize = 240;

/// A sliding window of frame build times.
#[derive(Clone, Debug, Default)]
pub struct FrameStats {
    samples: VecDeque<Duration>,
    total_frames: u64,
}

/// Summary of the frames in a [`FrameStats`] window.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct FrameSummary {
    /// Frames recorded since the window opened.
    pub total_frames: u64,
    /// Frames in the summary window.
    pub frames: usize,
    pub mean_ms: f64,
    pub p95_ms: f64,
    pub max_ms: f64,
}

impl std::fmt::Display for FrameSummary {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "frame build time over the last {} frames: mean {:.2} ms, p95 {:.2} ms, max {:.2} ms ({} frames in total)",
            self.frames, self.mean_ms, self.p95_ms, self.max_ms, self.total_frames
        )
    }
}

impl FrameStats {
    pub fn record(&mut self, duration: Duration) {
        if self.samples.len() >= WINDOW {
            self.samples.pop_front();
        }
        self.samples.push_back(duration);
        self.total_frames = self.total_frames.saturating_add(1);
    }

    pub fn total_frames(&self) -> u64 {
        self.total_frames
    }

    /// The most recent frame's build time.
    pub fn last(&self) -> Option<Duration> {
        self.samples.back().copied()
    }

    pub fn summary(&self) -> FrameSummary {
        let ms = |d: &Duration| d.as_secs_f64() * 1000.0;
        let mut sorted: Vec<f64> = self.samples.iter().map(ms).collect();
        sorted.sort_by(f64::total_cmp);
        let frames = sorted.len();
        if frames == 0 {
            return FrameSummary {
                total_frames: self.total_frames,
                ..FrameSummary::default()
            };
        }
        let p95_index = ((frames as f64 * 0.95).ceil() as usize).clamp(1, frames) - 1;
        FrameSummary {
            total_frames: self.total_frames,
            frames,
            mean_ms: sorted.iter().sum::<f64>() / frames as f64,
            p95_ms: sorted.get(p95_index).copied().unwrap_or(0.0),
            max_ms: sorted.last().copied().unwrap_or(0.0),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn summary_of_samples() {
        let mut s = FrameStats::default();
        assert_eq!(s.summary().frames, 0);
        assert_eq!(s.last(), None);
        for ms in 1..=100 {
            s.record(Duration::from_millis(ms));
        }
        assert_eq!(s.last(), Some(Duration::from_millis(100)));
        let sum = s.summary();
        assert_eq!(sum.frames, 100);
        assert!((sum.mean_ms - 50.5).abs() < 1e-9);
        assert!((sum.p95_ms - 95.0).abs() < 1e-9);
        assert!((sum.max_ms - 100.0).abs() < 1e-9);
        assert!(sum.to_string().contains("p95 95.00 ms"));
    }

    #[test]
    fn window_slides() {
        let mut s = FrameStats::default();
        for _ in 0..WINDOW {
            s.record(Duration::from_millis(50));
        }
        for _ in 0..WINDOW {
            s.record(Duration::from_millis(1));
        }
        let sum = s.summary();
        assert_eq!(sum.frames, WINDOW);
        assert_eq!(sum.total_frames, 2 * WINDOW as u64);
        assert!((sum.max_ms - 1.0).abs() < 1e-9);
        assert_eq!(s.total_frames(), 2 * WINDOW as u64);
    }
}
