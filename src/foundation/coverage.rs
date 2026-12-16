//! Line coverage for the `test` command, read from the LCOV file that `cargo llvm-cov` writes.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::Path;

use serde::Serialize;

use crate::console::clap;
use crate::console::color::Colors;
use crate::console::theme::Tone;

/// How the `test` command reports coverage.
#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
pub(super) enum Reporter {
    /// A table for people, with each file's uncovered lines.
    Console,
    /// One JSON object on stdout, for agents and tools.
    Json,
}

#[derive(Debug, Serialize)]
pub(super) struct Coverage {
    total: f64,
    files: Vec<FileCoverage>,
}

#[derive(Debug, Serialize)]
struct FileCoverage {
    path: String,
    lines: usize,
    covered: usize,
    percent: f64,
    uncovered: Vec<String>,
}

impl Coverage {
    /// Read an LCOV report, naming files relative to `base_path` when they're inside it.
    pub(super) fn from_lcov(lcov: &str, base_path: &Path) -> Self {
        let mut files = Vec::new();
        let mut path = None;
        let mut hits = BTreeMap::new();

        for record in lcov.lines() {
            if let Some(source) = record.strip_prefix("SF:") {
                path = Some(
                    Path::new(source)
                        .strip_prefix(base_path)
                        .unwrap_or(Path::new(source))
                        .display()
                        .to_string(),
                );
            } else if let Some(data) = record.strip_prefix("DA:") {
                let mut fields = data.split(',');
                let (Some(Ok(line)), Some(Ok(count))) = (
                    fields.next().map(str::parse::<u32>),
                    fields.next().map(str::parse::<u64>),
                ) else {
                    continue;
                };
                *hits.entry(line).or_insert(false) |= count > 0;
            } else if record == "end_of_record"
                && let Some(path) = path.take()
            {
                files.push(FileCoverage::new(path, &std::mem::take(&mut hits)));
            }
        }
        files.sort_by(|a, b| a.path.cmp(&b.path));

        let lines = files.iter().map(|file| file.lines).sum();
        let covered = files.iter().map(|file| file.covered).sum();

        Self {
            total: percent(covered, lines),
            files,
        }
    }

    pub(super) const fn total(&self) -> f64 {
        self.total
    }

    /// The report as a line per file, with dots out to `width` columns, and the total.
    pub(super) fn render(&self, width: usize, colors: Colors) -> String {
        let mut output = String::new();
        for file in &self.files {
            let percent = format!("{:.1}%", file.percent);
            let (tail, tail_width) = if file.uncovered.is_empty() {
                (Tone::Success.paint(&percent, colors), percent.len())
            } else {
                let ranges = file.uncovered.join(", ");
                let width = ranges.len() + 3 + percent.len();
                (
                    format!(
                        "{} / {}",
                        Tone::Warning.paint(ranges, colors),
                        Tone::Warning.paint(&percent, colors)
                    ),
                    width,
                )
            };
            let dots = width.saturating_sub(file.path.chars().count() + tail_width + 4).max(3);
            let _ = writeln!(
                output,
                "  {} {} {tail}",
                file.path,
                Tone::Muted.paint(".".repeat(dots), colors)
            );
        }
        let _ = write!(output, "\n  Total: {:.1}%", self.total);

        output
    }
}

impl FileCoverage {
    /// A file's coverage from whether each executable line ran, grouping uncovered lines into
    /// ranges that no covered line interrupts, such as `12..14` across a blank line.
    fn new(path: String, hits: &BTreeMap<u32, bool>) -> Self {
        let covered = hits.values().filter(|hit| **hit).count();
        let mut ranges: Vec<(u32, u32)> = Vec::new();
        let mut open = false;
        for (&line, &hit) in hits {
            if hit {
                open = false;
                continue;
            }

            match ranges.last_mut() {
                Some((_, end)) if open => *end = line,
                _ => ranges.push((line, line)),
            }
            open = true;
        }

        Self {
            path,
            lines: hits.len(),
            covered,
            percent: percent(covered, hits.len()),
            uncovered: ranges
                .into_iter()
                .map(|(start, end)| {
                    if start == end {
                        start.to_string()
                    } else {
                        format!("{start}..{end}")
                    }
                })
                .collect(),
        }
    }
}

fn percent(covered: usize, lines: usize) -> f64 {
    if lines == 0 {
        return 100.0;
    }

    (covered as f64 * 1000.0 / lines as f64).round() / 10.0
}

#[cfg(test)]
mod tests {
    use super::*;

    const LCOV: &str = "\
SF:/app/src/routes/web.rs
DA:3,1
DA:4,0
DA:5,0
DA:8,0
DA:9,2
DA:12,0
end_of_record
SF:/app/src/app.rs
DA:1,4
DA:2,4
end_of_record
";

    #[test]
    fn uncovered_lines_group_until_a_covered_line_runs() {
        let coverage = Coverage::from_lcov(LCOV, Path::new("/app"));

        let web = &coverage.files[1];
        assert_eq!(web.path, "src/routes/web.rs");
        assert_eq!((web.lines, web.covered), (6, 2));
        assert_eq!(web.uncovered, ["4..8", "12"]);
        assert_eq!(web.percent, 33.3);
    }

    #[test]
    fn the_total_weighs_files_by_their_lines() {
        let coverage = Coverage::from_lcov(LCOV, Path::new("/app"));

        assert_eq!(coverage.files[0].path, "src/app.rs");
        assert_eq!(coverage.total, 50.0);
    }

    #[test]
    fn a_line_counted_twice_is_covered_when_either_count_ran() {
        let coverage = Coverage::from_lcov(
            "SF:/app/src/lib.rs\nDA:7,0\nDA:7,3\nDA:8,0\nend_of_record\n",
            Path::new("/app"),
        );

        assert_eq!(coverage.files[0].uncovered, ["8"]);
        assert_eq!(coverage.total, 50.0);
    }

    #[test]
    fn the_console_report_lines_up_each_file_to_the_width() {
        let coverage = Coverage::from_lcov(LCOV, Path::new("/app"));

        let report = coverage.render(50, Colors::Plain);

        assert_eq!(
            report,
            "  src/app.rs .............................. 100.0%\n  src/routes/web.rs ............. 4..8, 12 / 33.3%\n\n  Total: 50.0%"
        );
        assert!(report.lines().take(2).all(|line| line.len() == 50), "{report}");
    }

    #[test]
    fn the_json_report_lists_files_and_their_uncovered_ranges() {
        let coverage = Coverage::from_lcov(LCOV, Path::new("/app"));

        assert_eq!(
            serde_json::to_value(&coverage).unwrap(),
            serde_json::json!({
                "total": 50.0,
                "files": [
                    {"path": "src/app.rs", "lines": 2, "covered": 2, "percent": 100.0, "uncovered": []},
                    {"path": "src/routes/web.rs", "lines": 6, "covered": 2, "percent": 33.3, "uncovered": ["4..8", "12"]},
                ],
            })
        );
    }
}
