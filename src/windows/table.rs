use super::work::{decode_text, read_prefix};
use csv::{ReaderBuilder, StringRecord};
use std::{
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
};
pub struct Table {
    pub rows: Vec<StringRecord>,
    pub width: usize,
    pub clipped: bool,
}
fn reader(s: &str, d: u8) -> csv::Reader<&[u8]> {
    ReaderBuilder::new()
        .has_headers(false)
        .flexible(true)
        .delimiter(d)
        .from_reader(s.as_bytes())
}
fn delimiter(s: &str, ext: &str) -> u8 {
    match ext {
        "tsv" => b'\t',
        "psv" => b'|',
        _ => {
            let sample = s.get(..16384).unwrap_or_else(|| {
                &s[..s
                    .char_indices()
                    .take_while(|(i, _)| *i <= 16384)
                    .last()
                    .map_or(0, |x| x.0)]
            });
            (*b";|\t,")
                .into_iter()
                .max_by_key(|d| {
                    let mut counts = std::collections::HashMap::new();
                    for r in reader(sample, *d)
                        .records()
                        .take(20)
                        .flatten()
                        .filter(|r| r.len() > 1)
                    {
                        *counts.entry(r.len()).or_insert(0) += 1;
                    }
                    counts
                        .into_iter()
                        .map(|(width, n)| (n, width))
                        .max()
                        .unwrap_or_default()
                })
                .unwrap()
        }
    }
}
pub fn load(path: &Path, len: u64, cancel: &AtomicBool) -> Option<Table> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    let mut size = len.min(512 * 1024);
    loop {
        let bytes = read_prefix(path, size, cancel).ok()?;
        if cancel.load(Ordering::Relaxed) {
            return None;
        }
        let clipped = len > bytes.len() as u64;
        let text = decode_text(&bytes, clipped)?;
        let table = parse(&text, &ext, clipped, cancel)?;
        if size >= len
            || !clipped
            || table.rows.len() >= 10000
            || size >= 8 * 1024 * 1024
            || table.width >= 512
        {
            return Some(table);
        }
        size = (size * 4).min(len);
    }
}
pub(super) fn parse(s: &str, ext: &str, partial: bool, cancel: &AtomicBool) -> Option<Table> {
    let (s, d) = match s.split_once('\n') {
        Some((h, rest))
            if ext == "csv"
                && h.trim_end().len() == 5
                && h.starts_with("sep=")
                && b",;\t|".contains(&h.as_bytes()[4]) =>
        {
            (rest, h.as_bytes()[4])
        }
        _ => (s, delimiter(s, ext)),
    };
    let mut rows = Vec::new();
    let mut width = 0;
    let mut count = 0;
    let mut clipped = partial;
    let mut input = reader(s, d);
    loop {
        if cancel.load(Ordering::Relaxed) {
            return None;
        }
        let mut r = StringRecord::new();
        if !input.read_record(&mut r).ok()? {
            break;
        }
        if partial && input.position().byte() >= s.len() as u64 {
            break;
        }
        count += r.len();
        if rows.len() == 10000 || count > 500000 || r.len() > 512 {
            clipped = true;
            break;
        }
        width = width.max(r.len());
        rows.push(r);
    }
    Some(Table {
        rows,
        width,
        clipped,
    })
}
impl Table {
    pub fn copy(&self, (a, b): (usize, usize), (x, y): (usize, usize)) -> Option<String> {
        if (a.abs_diff(x) + 1) * (b.abs_diff(y) + 1) > 500000 {
            return None;
        }
        let mut w = csv::WriterBuilder::new()
            .delimiter(b'\t')
            .terminator(csv::Terminator::CRLF)
            .from_writer(Vec::new());
        for r in &self.rows[a.min(x)..=a.max(x)] {
            w.write_record((b.min(y)..=b.max(y)).map(|i| r.get(i).unwrap_or("")))
                .ok()?;
        }
        String::from_utf8(w.into_inner().ok()?).ok()
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn read(s: &str, e: &str) -> Table {
        parse(s, e, false, &AtomicBool::new(false)).unwrap()
    }
    #[test]
    fn multiline() {
        let t = read("a;b\n\"a;\nb\";\"x\"\"y\"\nz", "csv");
        assert_eq!(t.rows[1].get(0), Some("a;\nb"));
        assert_eq!(
            t.copy((2, 1), (1, 0)).unwrap(),
            "\"a;\nb\"\t\"x\"\"y\"\r\nz\t\r\n"
        );
    }
    #[test]
    fn limits() {
        let t = read(&"x,y\n".repeat(10001), "csv");
        assert_eq!(t.rows.len(), 10000);
        assert!(t.clipped);
        assert_eq!(read("x,y|z", "psv").width, 2);
        assert_eq!(read("a,b\tz", "tsv").width, 2);
        assert_eq!(read("sep=;\na;b,c,d", "csv").width, 2);
    }
}
