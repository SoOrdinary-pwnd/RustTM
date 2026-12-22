//! The search engine behind the island's search tab: an in-memory index of file names, a
//! forgiving matcher (word starts, initials, one typo), and a small calculator.
//! No Windows calls, so it can be tested anywhere.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

/// Most entries kept. Folders are read level by level, so what gets cut is the deepest.
const MAX_ENTRIES: usize = 400_000;

/// Folders that only hold machine-made files.
const SKIP_DIRS: &[&str] = &[
    "node_modules", "appdata", "application data", "local settings", "__pycache__", "site-packages", "venv", "$recycle.bin",
    "system volume information", "windowsapps", "xboxgames", "steamapps",
];

/// Only skipped at the top of a drive: anywhere else they can be the user's own folders.
/// ("Users": the user's own folder is read on its own.)
const SKIP_AT_ROOT: &[&str] = &[
    "windows", "program files", "program files (x86)", "programdata", "recovery", "perflogs", "msocache", "windows.old",
    "$windows.~bt", "$winreagent", "documents and settings", "users",
];

const NO_PARENT: u32 = u32::MAX;

pub struct Entry {
    parent: u32,
    name: Box<str>,
    /// Seconds since 1970.
    modified: u32,
    pub dir: bool,
}

#[derive(Default)]
pub struct Index {
    /// Folders that were read, as (parent folder, name); roots hold their full path.
    dirs: Vec<(u32, Box<str>)>,
    pub entries: Vec<Entry>,
}

fn skip(name: &str, at_root: bool) -> bool {
    let is = |list: &[&str]| list.iter().any(|s| name.eq_ignore_ascii_case(s));
    name.starts_with('.') || is(SKIP_DIRS) || (at_root && is(SKIP_AT_ROOT))
}

impl Index {
    /// Read `roots`. `stop` is asked now and then and ends the walk early.
    pub fn build(roots: &[PathBuf], stop: impl Fn() -> bool) -> Self {
        let mut ix = Index::default();
        let mut queue: VecDeque<(u32, PathBuf)> = VecDeque::new();
        for r in roots {
            ix.dirs.push((NO_PARENT, r.to_string_lossy().into()));
            queue.push_back((ix.dirs.len() as u32 - 1, r.clone()));
        }
        while let Some((id, path)) = queue.pop_front() {
            if ix.entries.len() >= MAX_ENTRIES || stop() {
                break;
            }
            let Ok(rd) = std::fs::read_dir(&path) else { continue };
            let at_root = path.parent().is_none();
            // A Rust build folder holds thousands of machine-made files.
            let cargo = path.join("Cargo.toml").is_file();
            for e in rd.flatten() {
                let os = e.file_name();
                let name = os.to_string_lossy();
                // On Windows both come with the listing: no extra disk access.
                let Ok(ft) = e.file_type() else { continue };
                if ft.is_symlink() || name.starts_with("~$") || name.eq_ignore_ascii_case("desktop.ini") {
                    continue;
                }
                let dir = ft.is_dir();
                if dir && (skip(&name, at_root) || (cargo && name == "target")) {
                    continue;
                }
                let modified = e
                    .metadata()
                    .ok()
                    .and_then(|m| m.modified().ok())
                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                    .map_or(0, |d| d.as_secs().min(u32::MAX as u64) as u32);
                ix.entries.push(Entry { parent: id, name: name.as_ref().into(), modified, dir });
                if dir {
                    ix.dirs.push((id, name.as_ref().into()));
                    queue.push_back((ix.dirs.len() as u32 - 1, e.path()));
                }
            }
        }
        ix.entries.shrink_to_fit();
        ix.dirs.shrink_to_fit();
        ix
    }

    pub fn folder(&self, e: &Entry) -> PathBuf {
        let mut parts = Vec::new();
        let mut i = e.parent;
        while i != NO_PARENT {
            let (up, name) = &self.dirs[i as usize];
            parts.push(name);
            i = *up;
        }
        parts.iter().rev().fold(PathBuf::new(), |p, s| p.join(&***s))
    }

    fn in_folder_names(&self, e: &Entry, word: &str) -> bool {
        let mut i = e.parent;
        while i != NO_PARENT {
            let (up, name) = &self.dirs[i as usize];
            if *up != NO_PARENT && find_ci(name, word).is_some() {
                return true;
            }
            i = *up;
        }
        false
    }

    /// The best `n` entries for `words` (lower case), as (score, name, full path, is folder).
    pub fn find(&self, words: &[String], now: u32, n: usize, boost: impl Fn(&Path) -> f32) -> Vec<(f32, String, PathBuf, bool)> {
        let mut hits: Vec<(f32, usize)> = Vec::new();
        for (i, e) in self.entries.iter().enumerate() {
            let (mut sum, mut in_name) = (0.0, false);
            let mut ok = true;
            for w in words {
                if let Some(s) = word_score(&e.name, w, false) {
                    sum += s;
                    in_name = true;
                } else if words.len() > 1 {
                    // Only checked after the name: "budget 2026" also finds 2026\budget.xlsx.
                    sum -= 1000.0;
                } else {
                    ok = false;
                    break;
                }
            }
            if !ok || !in_name {
                continue;
            }
            if sum < 0.0 {
                // Some words weren't in the name: they have to be in the folders above it.
                sum = 0.0;
                for w in words {
                    match word_score(&e.name, w, false) {
                        Some(s) => sum += s,
                        None if self.in_folder_names(e, w) => sum += 12.0,
                        None => {
                            ok = false;
                            break;
                        }
                    }
                }
                if !ok {
                    continue;
                }
            }
            let mut s = sum / words.len() as f32;
            s -= (e.name.chars().count() as f32 / 12.0).min(8.0);
            s += if e.dir { 6.0 } else { 0.0 };
            s += recency(e.modified, now);
            hits.push((s, i));
        }
        let by = |a: &(f32, usize), b: &(f32, usize)| b.0.total_cmp(&a.0).then(a.1.cmp(&b.1));
        let keep = (n * 8).max(64);
        if hits.len() > keep {
            hits.select_nth_unstable_by(keep, by);
            hits.truncate(keep);
        }
        let mut out: Vec<_> = hits
            .into_iter()
            .map(|(s, i)| {
                let e = &self.entries[i];
                let path = self.folder(e).join(&*e.name);
                (s + boost(&path), e.name.to_string(), path, e.dir)
            })
            .collect();
        out.sort_by(|a, b| b.0.total_cmp(&a.0));
        out.truncate(n);
        out
    }

    /// The files changed last.
    pub fn recent(&self, n: usize) -> Vec<(String, PathBuf)> {
        let mut v: Vec<&Entry> = self.entries.iter().filter(|e| !e.dir).collect();
        if v.len() > n {
            v.select_nth_unstable_by_key(n, |e| std::cmp::Reverse(e.modified));
            v.truncate(n);
        }
        v.sort_by_key(|e| std::cmp::Reverse(e.modified));
        v.into_iter().map(|e| (e.name.to_string(), self.folder(e).join(&*e.name))).collect()
    }
}

/// Up to 14 points for files touched lately.
fn recency(modified: u32, now: u32) -> f32 {
    let days = now.saturating_sub(modified) as f32 / 86_400.0;
    14.0 / (1.0 + days / 7.0)
}

/// Position of `needle` (lower case) in `hay`, ignoring case.
fn find_ci(hay: &str, needle: &str) -> Option<usize> {
    let (h, n) = (hay.as_bytes(), needle.as_bytes());
    if n.is_empty() || n.len() > h.len() {
        return None;
    }
    if needle.is_ascii() {
        return (0..=h.len() - n.len()).find(|&i| h[i].eq_ignore_ascii_case(&n[0]) && h[i..i + n.len()].eq_ignore_ascii_case(n));
    }
    hay.to_lowercase().find(needle)
}

/// Does a word start at byte `i`? ("my-Report2.pdf": m, R, 2, p)
fn word_start(s: &str, i: usize) -> bool {
    let b = s.as_bytes();
    if i == 0 || i >= b.len() {
        return i == 0;
    }
    let (a, c) = (b[i - 1], b[i]);
    (a < 128 && !a.is_ascii_alphanumeric())
        || (a.is_ascii_lowercase() && c.is_ascii_uppercase())
        || (a.is_ascii_alphabetic() && c.is_ascii_digit())
}

/// How well `word` (lower case) fits `name`; `None` = not at all. `fuzzy` also accepts
/// initials ("vsc" → Visual Studio Code) and one typo ("spotfy" → Spotify).
pub fn word_score(name: &str, word: &str, fuzzy: bool) -> Option<f32> {
    if let Some(i) = find_ci(name, word) {
        if i == 0 {
            let stem = name.rfind('.').filter(|d| *d > 0).unwrap_or(name.len());
            return Some(if word.len() == name.len() || word.len() == stem { 100.0 } else { 82.0 });
        }
        if word_start(name, i) {
            return Some(66.0);
        }
        // A later match may be at a word start ("report" in "myreport Report").
        let mut from = i + 1;
        while from < name.len() {
            if name.is_char_boundary(from)
                && let Some(j) = find_ci(&name[from..], word)
            {
                if word_start(name, from + j) {
                    return Some(64.0);
                }
                from += j + 1;
            } else if name.is_char_boundary(from) {
                break;
            } else {
                from += 1;
            }
        }
        return Some(42.0);
    }
    if !fuzzy {
        return None;
    }
    let low = name.to_lowercase();
    let words: Vec<&str> = low.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).collect();
    let initials: String = words.iter().filter_map(|w| w.chars().next()).collect();
    if word.chars().count() >= 2 && initials.starts_with(word) {
        return Some(60.0);
    }
    let n = word.chars().count();
    if n >= 4 {
        let q: Vec<char> = word.chars().collect();
        for w in &words {
            let c: Vec<char> = w.chars().collect();
            // Also while still typing: compare with the beginning of the word.
            for len in [n - 1, n, n + 1] {
                if len <= c.len() && one_edit(&q, &c[..len]) {
                    return Some(if len == c.len() { 40.0 } else { 30.0 });
                }
            }
        }
    }
    None
}

/// Are the words one typo apart (one letter more, less, different, or two swapped)?
fn one_edit(a: &[char], b: &[char]) -> bool {
    let p = a.iter().zip(b).take_while(|(x, y)| x == y).count();
    let (ra, rb) = (&a[p..], &b[p..]);
    if ra.is_empty() && rb.is_empty() {
        return true;
    }
    (!ra.is_empty() && !rb.is_empty() && ra[1..] == rb[1..])
        || (!ra.is_empty() && ra[1..] == *rb)
        || (!rb.is_empty() && *ra == rb[1..])
        || (ra.len() >= 2 && rb.len() >= 2 && ra[0] == rb[1] && ra[1] == rb[0] && ra[2..] == rb[2..])
}

/// Score of a short name (app, setting, window) for all `words`.
pub fn name_score(name: &str, extra: &str, words: &[String]) -> Option<f32> {
    let mut sum = 0.0;
    for w in words {
        sum += word_score(name, w, true).or_else(|| word_score(extra, w, false).map(|s| s * 0.6))?;
    }
    Some(sum / words.len().max(1) as f32 - (name.chars().count() as f32 / 12.0).min(5.0))
}

pub fn words(query: &str) -> Vec<String> {
    query.to_lowercase().split_whitespace().take(8).map(str::to_string).collect()
}

// ------------------------------------------------------------------------------------------
// calculator

/// "2+2*3", "15% of 240", "sqrt(2)", "5 x 3" → the result; `None` when it isn't a sum.
pub fn calc(q: &str) -> Option<String> {
    let s = q.trim().trim_end_matches('=').to_lowercase().replace(" of ", "*").replace(['×', '✕'], "*").replace('÷', "/").replace("**", "^");
    if !s.contains(|c: char| c.is_ascii_digit()) && !s.contains("pi") || s.len() > 200 {
        return None;
    }
    // A plain number, date-like text or a file name isn't a sum.
    if !s.trim_start_matches('-').contains(['+', '-', '*', '/', '^', '%', '(', 'x']) {
        return None;
    }
    let chars: Vec<char> = s.chars().filter(|c| !c.is_whitespace() && *c != ',').collect();
    let mut p = Calc { c: chars, i: 0, depth: 0 };
    let v = p.sum()?;
    if p.i != p.c.len() || !v.is_finite() {
        return None;
    }
    let r = (v * 1e10).round() / 1e10;
    let v = if r.is_finite() && v.abs() > 1e-6 { r } else { v };
    if v != 0.0 && (v.abs() >= 1e15 || v.abs() < 1e-6) {
        return Some(format!("{v:e}"));
    }
    Some(format!("{}", if v == 0.0 { 0.0 } else { v }))
}

struct Calc {
    c: Vec<char>,
    i: usize,
    depth: u32,
}

impl Calc {
    fn eat(&mut self, c: char) -> bool {
        let hit = self.c.get(self.i) == Some(&c);
        self.i += usize::from(hit);
        hit
    }
    fn sum(&mut self) -> Option<f64> {
        let mut v = self.product()?.0;
        loop {
            let sign = if self.eat('+') {
                1.0
            } else if self.eat('-') {
                -1.0
            } else {
                return Some(v);
            };
            let (r, percent) = self.product()?;
            // "200 + 10%" adds 10 % of 200.
            v += sign * if percent { v * r } else { r };
        }
    }
    /// Value, and whether it was just a percentage.
    fn product(&mut self) -> Option<(f64, bool)> {
        let (mut v, mut percent) = self.unary()?;
        loop {
            if self.eat('*') || self.eat('x') {
                v *= self.unary()?.0;
            } else if self.eat('/') {
                v /= self.unary()?.0;
            } else {
                return Some((v, percent));
            }
            percent = false;
        }
    }
    fn unary(&mut self) -> Option<(f64, bool)> {
        self.depth += 1;
        if self.depth > 64 {
            return None;
        }
        let r = if self.eat('-') {
            self.unary().map(|(v, p)| (-v, p))
        } else {
            self.power()
        };
        self.depth -= 1;
        r
    }
    fn power(&mut self) -> Option<(f64, bool)> {
        let mut v = self.atom()?;
        let mut percent = false;
        if self.eat('%') {
            v /= 100.0;
            percent = true;
        }
        if self.eat('^') {
            return Some((v.powf(self.unary()?.0), false));
        }
        Some((v, percent))
    }
    fn atom(&mut self) -> Option<f64> {
        if self.eat('(') {
            self.depth += 1;
            if self.depth > 64 {
                return None;
            }
            let v = self.sum()?;
            self.depth -= 1;
            return self.eat(')').then_some(v);
        }
        let rest: String = self.c[self.i..].iter().take(5).collect();
        if rest.starts_with("pi") {
            self.i += 2;
            return Some(std::f64::consts::PI);
        }
        if rest.starts_with("sqrt(") {
            self.i += 4;
            return self.atom().map(f64::sqrt);
        }
        let from = self.i;
        while self.c.get(self.i).is_some_and(|c| c.is_ascii_digit() || *c == '.') {
            self.i += 1;
        }
        self.c[from..self.i].iter().collect::<String>().parse().ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sums() {
        let c = |s: &str| calc(s).unwrap_or_default();
        assert_eq!(c("2+2*3"), "8");
        assert_eq!(c("15% of 240"), "36");
        assert_eq!(c("200 + 10%"), "220");
        assert_eq!(c("-3^2"), "-9");
        assert_eq!(c("0.1+0.2"), "0.3");
        assert_eq!(c("(1+2)*(3-4)"), "-3");
        assert_eq!(c("5 x 3"), "15");
        assert_eq!(c("sqrt(16)+1"), "5");
        assert_eq!(c("1,200/4"), "300");
        assert_eq!(c("2^10"), "1024");
        for bad in ["report 2", "1/0", "2+", "chapter-5", "2026", "xbox", "(", "7zip"] {
            assert_eq!(calc(bad), None, "{bad}");
        }
    }

    #[test]
    fn matching() {
        let s = |n: &str, w: &str| word_score(n, w, true);
        assert!(s("Visual Studio Code", "vsc").is_some());
        assert!(s("Spotify", "spotfy").is_some());
        assert!(s("Spotify", "psotify").is_some());
        assert!(s("Discord", "steam").is_none());
        assert!(s("report.pdf", "report") > s("my report.pdf", "report"));
        assert!(s("my report.pdf", "report") > s("myreport.pdf", "report"));
        assert!(s("تقرير الفيزياء.pdf", "الفيزياء").is_some());
        assert!(s("Émile notes", "émile").is_some());
        assert!(s("aéreport Report", "report").is_some());
    }

    #[test]
    fn index() {
        let d = std::env::temp_dir().join(format!("rusttm-index-{}", std::process::id()));
        for f in ["Uni/PHY102/Lab report.docx", "Uni/STT201/Lab report.docx", "node_modules/report.js", "notes.txt"] {
            let p = d.join(f);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, "x").unwrap();
        }
        let ix = Index::build(std::slice::from_ref(&d), || false);
        let now = std::time::SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() as u32;
        let r = ix.find(&words("report"), now, 10, |_| 0.0);
        assert_eq!(r.len(), 2);
        let r = ix.find(&words("report phy"), now, 10, |_| 0.0);
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].2, d.join("Uni/PHY102/Lab report.docx"));
        assert_eq!(ix.recent(10).len(), 3);
        std::fs::remove_dir_all(&d).unwrap();
    }
}
