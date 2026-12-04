//! Reading the CSV that `typeperf` writes, and the counter names the summary looks for.
//!
//! typeperf's first header cell is `(PDH-CSV 4.0) (<time zone>)(<bias>)`, the rest are counter
//! paths with the machine name in front (`\\HOST\Process(mpdf)\% Processor Time`). Each row is a
//! local timestamp and one value per counter; a counter with no value in that second is `" "`.
//! The file comes from another machine, so nothing here trusts its shape.

use chrono::NaiveDateTime;

/// typeperf's timestamp format, which `phases.json` and `gdi.csv` use as well.
pub const TIME_FORMAT: &str = "%m/%d/%Y %H:%M:%S%.3f";

/// Counter names, in one place so a name Windows spells differently is fixed once.
pub mod names {
    pub const PROCESS: &str = "Process";
    pub const PROCESSOR_TIME: &str = "% Processor Time";
    pub const ID_PROCESS: &str = "ID Process";
    pub const HANDLE_COUNT: &str = "Handle Count";
    pub const REMOTEFX_GRAPHICS: &str = "RemoteFX Graphics";
    pub const OUTPUT_FPS: &str = "Output Frames/Second";
    pub const SKIPPED_SERVER_FPS: &str = "Frames Skipped/Second - Insufficient Server Resources";
    pub const ENCODING_TIME: &str = "Average Encoding Time";
    pub const REMOTEFX_NETWORK: &str = "RemoteFX Network";
    pub const TOTAL_SENT_RATE: &str = "Total Sent Rate";
    pub const INPUT_DELAY_PER_PROCESS: &str = "User Input Delay per Process";
    pub const MAX_INPUT_DELAY: &str = "Max Input Delay";
    /// The process name of Windows' own Remote Desktop client.
    pub const MSTSC: &str = "mstsc";
}

/// Largest typeperf CSV `summarize` reads; a 40 s run with every process is a few megabytes.
pub const MAX_CSV_BYTES: u64 = 64 * 1024 * 1024;

/// What a run needs to know about counter names: they are English. Windows names its counters in
/// the system's language, and `counters.txt` and the summary use the English names, so on a
/// German server, for instance, typeperf finds none or the summary none of what it reads.
pub const ENGLISH_COUNTERS: &str = "rds-bench reads Windows' English counter names; on a Windows installed in another language the counters have other names, so measure on an English installation";

/// Checks typeperf's header line for the English Process and RemoteFX counters.
pub fn english_counters(header: &str) -> Result<(), String> {
    let has = |object: &str, counter: &str| header.contains(&format!("\\{object}(")) && header.contains(&format!(")\\{counter}\""));
    if has(names::PROCESS, names::PROCESSOR_TIME) && has(names::REMOTEFX_GRAPHICS, names::OUTPUT_FPS) {
        Ok(())
    } else {
        Err(format!("counters.csv lacks the Process and RemoteFX Graphics counters by their English names. {ENGLISH_COUNTERS}"))
    }
}

/// Most counter columns accepted, so a hostile header cannot make every row allocate without end.
const MAX_COLUMNS: usize = 100_000;

/// Most values (rows × counters) kept, about 256 MiB. Short rows are padded with `None`, so a
/// file of timestamp-only lines under a wide header would otherwise ask for terabytes.
const MAX_CELLS: usize = 16 * 1024 * 1024;

/// One counter's values, one per row, `None` where typeperf had no value.
#[derive(Debug, Clone, PartialEq)]
pub struct Column {
    /// The counter path without the machine name, such as `\Process(mpdf)\% Processor Time`.
    pub path: String,
    pub values: Vec<Option<f64>>,
}

/// The parsed CSV: one time per row and one column per counter.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Samples {
    pub times: Vec<NaiveDateTime>,
    pub columns: Vec<Column>,
}

/// A counter path split into its parts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CounterPath<'a> {
    pub object: &'a str,
    pub instance: Option<&'a str>,
    pub counter: &'a str,
}

/// Splits `\Object(instance)\Counter` (machine name already removed). Instance names may hold
/// parentheses of their own, so the instance runs from the first `(` to the last `)`.
pub fn split_path(path: &str) -> Option<CounterPath<'_>> {
    let rest = path.strip_prefix('\\')?;
    let (object_part, counter) = rest.rsplit_once('\\')?;
    if counter.is_empty() || object_part.is_empty() {
        return None;
    }
    match object_part.find('(') {
        Some(open) if object_part.ends_with(')') => {
            let object = object_part.get(..open)?;
            let instance = object_part.get(open + 1..object_part.len() - 1)?;
            Some(CounterPath { object, instance: Some(instance), counter })
        }
        _ => Some(CounterPath { object: object_part, instance: None, counter }),
    }
}

/// Drops a leading `\\MACHINE` from a counter path.
fn without_machine(path: &str) -> &str {
    match path.strip_prefix("\\\\") {
        Some(rest) => rest.find('\\').and_then(|i| rest.get(i..)).unwrap_or(path),
        None => path,
    }
}

/// Parses the CSV typeperf writes with `-f CSV`.
pub fn parse_typeperf(csv: &str) -> Result<Samples, String> {
    let mut lines = csv.lines().enumerate().filter(|(_, l)| !l.trim().is_empty());
    let Some((_, header)) = lines.next() else {
        return Err("the counter file is empty".into());
    };
    let header = split_csv_line(header).map_err(|e| format!("line 1: {e}"))?;
    match header.first() {
        Some(first) if first.starts_with("(PDH-CSV") => {}
        _ => return Err("line 1: not a typeperf CSV (the first cell should start with `(PDH-CSV`)".into()),
    }
    if header.len() > MAX_COLUMNS + 1 {
        return Err(format!("line 1: more than {MAX_COLUMNS} counters"));
    }
    let mut columns: Vec<Column> = header.iter().skip(1).map(|p| Column { path: without_machine(p).to_owned(), values: Vec::new() }).collect();
    let mut times = Vec::new();
    for (index, line) in lines {
        let number = index + 1;
        let cells = split_csv_line(line).map_err(|e| format!("line {number}: {e}"))?;
        let Some(stamp) = cells.first() else { continue };
        let time = NaiveDateTime::parse_from_str(stamp.trim(), TIME_FORMAT).map_err(|e| format!("line {number}: timestamp `{stamp}`: {e}"))?;
        if times.len().saturating_add(1).saturating_mul(columns.len()) > MAX_CELLS {
            return Err(format!("line {number}: more than {MAX_CELLS} values (rows × counters)"));
        }
        times.push(time);
        // A row cut short (typeperf stopped mid-line) leaves the remaining counters empty;
        // cells beyond the header are ignored.
        for (i, column) in columns.iter_mut().enumerate() {
            column.values.push(cells.get(i + 1).and_then(|c| parse_value(c)));
        }
    }
    Ok(Samples { times, columns })
}

/// A finite number, or `None` for typeperf's blank `" "` or anything unreadable.
fn parse_value(cell: &str) -> Option<f64> {
    cell.trim().parse::<f64>().ok().filter(|v| v.is_finite())
}

/// Splits one CSV line: cells in double quotes may hold commas and `""` for a quote.
pub(crate) fn split_csv_line(line: &str) -> Result<Vec<String>, String> {
    let mut cells = Vec::new();
    let mut cell = String::new();
    let mut quoted = false;
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        match (quoted, c) {
            (true, '"') if chars.peek() == Some(&'"') => {
                chars.next();
                cell.push('"');
            }
            (true, '"') => quoted = false,
            (true, c) => cell.push(c),
            (false, '"') => quoted = true,
            (false, ',') => cells.push(std::mem::take(&mut cell)),
            (false, '\r') => {}
            (false, c) => cell.push(c),
        }
        if cells.len() > MAX_COLUMNS + 1 {
            return Err(format!("more than {MAX_COLUMNS} cells"));
        }
    }
    if quoted {
        return Err("a quoted cell is not closed".into());
    }
    cells.push(cell);
    Ok(cells)
}

#[cfg(test)]
mod tests {
    #[test]
    fn counter_names_must_be_english() {
        let english = "\"(PDH-CSV 4.0)\",\"\\\\H\\Process(mpdf)\\% Processor Time\",\"\\\\H\\RemoteFX Graphics(RDP-Tcp 1)\\Output Frames/Second\"";
        assert!(super::english_counters(english).is_ok());
        let german = "\"(PDH-CSV 4.0)\",\"\\\\H\\Prozess(mpdf)\\Prozessorzeit (%)\"";
        assert!(super::english_counters(german).unwrap_err().contains("English"));
    }

    use super::*;

    const CSV: &str = "\"(PDH-CSV 4.0) (W. Europe Standard Time)(-60)\",\"\\\\BENCH\\Process(mpdf)\\% Processor Time\",\"\\\\BENCH\\RemoteFX Graphics(RDP-Tcp 0)\\Output Frames/Second\"\r\n\
\"12/04/2026 14:03:01.123\",\"12.5\",\"30\"\r\n\
\"12/04/2026 14:03:02.124\",\" \",\"29\"\r\n\
\"12/04/2026 14:03:03.125\",\"7\",\"28.5\"\r\n";

    #[test]
    fn typeperf_csv_with_blank_samples_parses() {
        let s = parse_typeperf(CSV).unwrap();
        assert_eq!(s.times.len(), 3);
        assert_eq!(s.times[0].format(TIME_FORMAT).to_string(), "12/04/2026 14:03:01.123");
        assert_eq!(s.columns.len(), 2);
        assert_eq!(s.columns[0].path, "\\Process(mpdf)\\% Processor Time");
        assert_eq!(s.columns[0].values, [Some(12.5), None, Some(7.0)]);
        assert_eq!(s.columns[1].values, [Some(30.0), Some(29.0), Some(28.5)]);
    }

    #[test]
    fn malformed_files_are_errors_not_panics() {
        assert!(parse_typeperf("").is_err());
        assert!(parse_typeperf("a,b\r\n1,2").unwrap_err().contains("PDH-CSV"));
        assert!(parse_typeperf("\"(PDH-CSV 4.0)\",\"x\"\r\n\"yesterday\",\"1\"").unwrap_err().contains("line 2"));
        assert!(parse_typeperf("\"(PDH-CSV 4.0)\",\"x\r\n").unwrap_err().contains("not closed"));
        // A short row leaves the missing counters empty; NaN is no number.
        let s = parse_typeperf("\"(PDH-CSV 4.0)\",\"\\a\\b\",\"\\c\\d\"\r\n\"12/04/2026 14:03:01.000\",\"NaN\"").unwrap();
        assert_eq!(s.columns[0].values, [None]);
        assert_eq!(s.columns[1].values, [None]);
    }

    #[test]
    fn a_wide_header_over_many_short_rows_is_refused_not_padded_without_end() {
        let mut csv = String::from("\"(PDH-CSV 4.0)\"");
        csv.push_str(&",\"\\a\\b\"".repeat(MAX_COLUMNS));
        csv.push_str("\r\n");
        let rows = MAX_CELLS / MAX_COLUMNS + 1;
        csv.push_str(&"\"12/04/2026 14:03:01.000\"\r\n".repeat(rows));
        let err = parse_typeperf(&csv).unwrap_err();
        assert!(err.contains(&format!("line {}", rows + 1)) && err.contains("values"), "{err}");
    }

    #[test]
    fn counter_paths_split_into_object_instance_and_counter() {
        assert_eq!(
            split_path("\\Process(mpdf#1)\\% Processor Time"),
            Some(CounterPath { object: "Process", instance: Some("mpdf#1"), counter: "% Processor Time" })
        );
        assert_eq!(
            split_path("\\User Input Delay per Process(1:42 <a (x).exe>)\\Max Input Delay").map(|p| p.instance),
            Some(Some("1:42 <a (x).exe>"))
        );
        assert_eq!(split_path("\\Memory\\Available MBytes").map(|p| p.instance), Some(None));
        assert_eq!(split_path("nonsense"), None);
        assert_eq!(without_machine("\\\\HOST\\Process(a)\\b"), "\\Process(a)\\b");
    }
}
