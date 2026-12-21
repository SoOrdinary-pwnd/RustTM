//! Right-to-left text (Arabic, Persian, Hebrew) for egui.
//!
//! egui 0.38 shapes text with harfrust (HarfBuzz), so Arabic letters already join correctly
//! and a run of Arabic is laid out right-to-left. What it doesn't do is bidi *reordering*
//! between runs: "أغنية - Song Name" would come out in logical order. [`visual_runs`] splits
//! the text into direction runs and words and returns them in visual (left-to-right on
//! screen) order; each piece is then laid out as its own section.

fn is_rtl(c: char) -> bool {
    matches!(c as u32, 0x0590..=0x08FF | 0xFB1D..=0xFDFF | 0xFE70..=0xFEFF)
}

fn is_ltr(c: char) -> bool {
    c.is_alphanumeric() && !is_rtl(c)
}

fn mirror(c: char) -> char {
    match c {
        '(' => ')',
        ')' => '(',
        '[' => ']',
        ']' => '[',
        '{' => '}',
        '}' => '{',
        '<' => '>',
        '>' => '<',
        '«' => '»',
        '»' => '«',
        x => x,
    }
}

/// `None` when the text has no RTL letters (lay it out as-is). Otherwise the direction runs
/// pieces in visual order; an RTL word stays in logical order (the shaper lays it out RTL).
pub fn visual_runs(s: &str) -> Option<Vec<String>> {
    if !s.chars().any(is_rtl) {
        return None;
    }
    let chars: Vec<char> = s.chars().collect();
    let base_rtl = chars.iter().find(|&&c| is_rtl(c) || is_ltr(c)).is_some_and(|&c| is_rtl(c));
    let strong = |c: char| -> Option<bool> {
        if is_rtl(c) {
            Some(true)
        } else if is_ltr(c) {
            Some(false)
        } else {
            None
        }
    };
    let mut runs: Vec<(bool, String)> = Vec::new();
    for (i, &c) in chars.iter().enumerate() {
        let rtl = strong(c).unwrap_or_else(|| {
            // Neutral (space, punctuation): joins its neighbours if both sides agree,
            // otherwise takes the paragraph direction.
            let before = chars[..i].iter().rev().find_map(|&x| strong(x));
            let after = chars[i + 1..].iter().find_map(|&x| strong(x));
            match (before, after) {
                (Some(a), Some(b)) if a == b => a,
                _ => base_rtl,
            }
        });
        match runs.last_mut() {
            Some((r, t)) if *r == rtl => t.push(c),
            _ => runs.push((rtl, c.to_string())),
        }
    }
    if base_rtl {
        runs.reverse();
    }
    // Inside a right-to-left run, put the words in visual order ourselves (each word is shaped
    // on its own, so the shaper only has to join letters) and mirror brackets. This works even
    // if spaces and letters end up coming from different font files.
    let mut out = Vec::new();
    for (rtl, t) in runs {
        if !rtl {
            out.push(t);
            continue;
        }
        let mut tokens: Vec<String> = Vec::new();
        let mut word = String::new();
        for c in t.chars() {
            if is_rtl(c) || c == '\u{200C}' || c == '\u{200D}' {
                word.push(c);
            } else {
                if !word.is_empty() {
                    tokens.push(std::mem::take(&mut word));
                }
                tokens.push(mirror(c).to_string());
            }
        }
        if !word.is_empty() {
            tokens.push(word);
        }
        tokens.reverse();
        out.extend(tokens);
    }
    Some(out)
}

/// Does the text need a CJK font (Chinese / Japanese / Korean)?
pub fn needs_cjk(s: &str) -> bool {
    s.chars().any(|c| {
        matches!(c as u32, 0x3040..=0x30FF | 0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xAC00..=0xD7AF | 0xF900..=0xFAFF)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn latin_untouched() {
        assert!(visual_runs("Hello").is_none());
    }

    #[test]
    fn rtl_paragraph_reorders_runs() {
        let r = visual_runs("مرحبا - Love").unwrap();
        assert_eq!(r, ["Love", " ", "-", " ", "مرحبا"]);
        let r = visual_runs("أغنية (Remix)").unwrap();
        assert_eq!(r, ["(", "Remix", ")", " ", "أغنية"]);
    }
}
