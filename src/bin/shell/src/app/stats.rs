//! The system stats overlay (Settings > System > Developer > Show system stats):
//! CPU use, memory, load and temperature, the size the UI is drawn at and
//! the signal the TV gets, in a corner of the screen.
//!
//! No event says these changed, so they are read once a second, and only
//! while the overlay is on and the screen awake (decision 0020).

use super::*;

/// How often the figures are read.
const EVERY: Duration = Duration::from_secs(1);

#[derive(Default)]
pub(super) struct StatsView {
    /// The next read, while the overlay shows.
    pub(super) next_at: Option<Instant>,
    /// The CPU's (busy, total) time at the last read, for the use since.
    cpu: Option<(u64, u64)>,
}

impl Shell {
    /// Shows, refreshes or hides the overlay as the setting says, after
    /// anything changed and at its deadline.
    pub(super) fn stats_tick(&mut self, now: Instant) {
        let on = self.store.get().show_system_stats && !self.asleep;
        if !on {
            if self.stats.next_at.take().is_some() {
                self.stats.cpu = None;
                if let Some(ui) = self.ui.upgrade() {
                    ui.set_sys_stats_labels("".into());
                    ui.set_sys_stats_values("".into());
                }
            }
            return;
        }
        if self.stats.next_at.is_some_and(|t| now < t) {
            return;
        }
        self.stats.next_at = Some(now + EVERY);
        let mut lines = read(&mut self.stats.cpu);
        if let Some(d) = self.display() {
            lines.extend(resolutions(d.mode, d.ui_size));
        }
        if let Some(ui) = self.ui.upgrade() {
            let labels: Vec<&str> = lines.iter().map(|l| l.0).collect();
            let values: Vec<&str> = lines.iter().map(|l| l.1.as_str()).collect();
            ui.set_sys_stats_labels(labels.join("\n").into());
            ui.set_sys_stats_values(values.join("\n").into());
        }
    }
}

/// The overlay's lines (label, value), from /proc and /sys. A figure that
/// can't be read is left out (a VM has no thermal zones).
fn read(prev_cpu: &mut Option<(u64, u64)>) -> Vec<(&'static str, String)> {
    let file = |p: &str| std::fs::read_to_string(p).unwrap_or_default();
    let mut lines = Vec::new();

    let cpu = cpu_times(&file("/proc/stat"));
    match (cpu, *prev_cpu) {
        (Some(now), Some(before)) => lines.push(("CPU", cpu_percent(before, now))),
        (Some(_), None) => lines.push(("CPU", "…".into())),
        _ => {}
    }
    *prev_cpu = cpu;

    if let Some((total, available)) = memory(&file("/proc/meminfo")) {
        let used = total.saturating_sub(available);
        lines.push((
            "RAM",
            format!(
                "{} / {} MiB  ({} %)",
                used >> 10,
                total >> 10,
                used * 100 / total.max(1)
            ),
        ));
    }

    if let Some(load) = file("/proc/loadavg").split_whitespace().next() {
        lines.push(("Load", load.to_string()));
    }

    if let Some(c) = hottest_zone() {
        lines.push(("Temp", format!("{c} °C")));
    }
    lines
}

/// The size the UI is drawn at (None: the CPU draws it, at the signal's),
/// and the signal the TV gets.
fn resolutions(signal: Mode, ui: Option<(u32, u32)>) -> [(&'static str, String); 2] {
    let size = |(w, h): (u32, u32)| format!("{w} × {h}");
    [
        ("UI", size(ui.unwrap_or(signal.size()))),
        (
            "Signal",
            format!("{}, {}", size(signal.size()), signal.rate_label()),
        ),
    ]
}

/// The CPU's busy and total time (all CPUs, in clock ticks) from
/// /proc/stat's first line. Idle and I/O wait count as not busy.
fn cpu_times(stat: &str) -> Option<(u64, u64)> {
    let line = stat.lines().find(|l| l.starts_with("cpu "))?;
    let v: Vec<u64> = line
        .split_whitespace()
        .skip(1)
        .take(8) // user nice system idle iowait irq softirq steal
        .filter_map(|f| f.parse().ok())
        .collect();
    if v.len() < 5 {
        return None;
    }
    let total: u64 = v.iter().sum();
    Some((total - v[3] - v[4], total))
}

/// The CPU use between two reads, as "12 %".
fn cpu_percent(before: (u64, u64), now: (u64, u64)) -> String {
    let busy = now.0.saturating_sub(before.0);
    let total = now.1.saturating_sub(before.1);
    if total == 0 {
        return "0 %".into();
    }
    format!("{} %", (busy * 100 + total / 2) / total)
}

/// Total and available memory in KiB, from /proc/meminfo.
fn memory(meminfo: &str) -> Option<(u64, u64)> {
    let field = |name: &str| {
        meminfo
            .lines()
            .find_map(|l| l.strip_prefix(name)?.strip_prefix(':'))
            .and_then(|v| v.split_whitespace().next()?.parse::<u64>().ok())
    };
    Some((field("MemTotal")?, field("MemAvailable")?))
}

/// The hottest thermal zone, in whole degrees Celsius.
fn hottest_zone() -> Option<i64> {
    std::fs::read_dir("/sys/class/thermal")
        .ok()?
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with("thermal_zone"))
        .filter_map(|e| std::fs::read_to_string(e.path().join("temp")).ok())
        .filter_map(|t| t.trim().parse::<i64>().ok())
        .max()
        .map(|milli| milli / 1000)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cpu_times_count_idle_and_iowait_as_not_busy() {
        let stat = "cpu  100 5 50 800 40 3 2 0 0 0\ncpu0 50 2 25 400 20 1 1 0 0 0\n";
        assert_eq!(cpu_times(stat), Some((160, 1000)));
        assert_eq!(cpu_times("intr 1 2 3\n"), None);
    }

    #[test]
    fn the_ui_and_the_signal_have_their_own_size() {
        let uhd = Mode::new(3840, 2160, 60.0);
        let [ui, signal] = resolutions(uhd, Some((1920, 1080)));
        assert_eq!(ui, ("UI", "1920 × 1080".into()));
        assert_eq!(signal, ("Signal", "3840 × 2160, 60 Hz".into()));
        assert_eq!(resolutions(uhd, None)[0].1, "3840 × 2160");
    }

    #[test]
    fn cpu_percent_is_the_use_between_reads() {
        assert_eq!(cpu_percent((160, 1000), (210, 1200)), "25 %");
        assert_eq!(cpu_percent((160, 1000), (160, 1000)), "0 %");
    }

    #[test]
    fn memory_reads_total_and_available() {
        let info = "MemTotal:        1010076 kB\nMemFree:          781244 kB\nMemAvailable:     862640 kB\n";
        assert_eq!(memory(info), Some((1010076, 862640)));
        assert_eq!(memory("MemTotal: 1 kB\n"), None);
    }
}
