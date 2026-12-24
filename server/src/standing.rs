use jiff::civil::Date;
use std::path::{Path, PathBuf};

const NAMES: [&str; 12] =
    ["january", "february", "march", "april", "may", "june", "july", "august", "september", "october", "november", "december"];
const MONTHS: [&str; 12] = ["jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec"];
const MARK: &str = " (dates passed)";

/// The standing document's sentences the user or a night chose to keep though
/// their dates have passed, one per line.
fn kept_path(config_dir: &Path, user: &str) -> PathBuf {
    crate::context::standing_path(config_dir, user).with_file_name("standing-kept.txt")
}

pub fn read_kept(config_dir: &Path, user: &str) -> Vec<String> {
    std::fs::read_to_string(kept_path(config_dir, user))
        .map_or_else(|_| Vec::new(), |s| s.lines().filter(|l| !l.trim().is_empty()).map(str::to_string).collect())
}

/// Remembers which of `flagged` the document still holds as kept on purpose,
/// and forgets kept sentences it no longer holds.
pub fn keep_unsettled(config_dir: &Path, user: &str, flagged: &[String]) -> std::io::Result<()> {
    let text = std::fs::read_to_string(crate::context::standing_path(config_dir, user)).unwrap_or_default();
    let held: Vec<&str> = sentences(&text);
    let mut kept: Vec<String> = read_kept(config_dir, user).into_iter().filter(|k| held.contains(&k.as_str())).collect();
    for f in flagged {
        if held.contains(&f.as_str()) && !kept.contains(f) {
            kept.push(f.clone());
        }
    }
    let path = kept_path(config_dir, user);
    if kept.is_empty() {
        return match std::fs::remove_file(&path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        };
    }
    crate::context::write_atomic(&path, &(kept.join("\n") + "\n"))
}

/// The document's sentences, trimmed: split at line ends and after a period or
/// 。 that closes one.
pub fn sentences(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    for line in text.lines() {
        let mut start = 0;
        let bytes: Vec<(usize, char)> = line.char_indices().collect();
        for (i, &(at, c)) in bytes.iter().enumerate() {
            let next_blank = bytes.get(i + 1).is_none_or(|(_, n)| n.is_whitespace());
            let ends = c == '。' || (c == '.' && next_blank);
            if ends {
                let end = at + c.len_utf8();
                push_trimmed(&mut out, &line[start..end]);
                start = end;
            }
        }
        push_trimmed(&mut out, &line[start..]);
    }
    out
}

fn push_trimmed<'a>(out: &mut Vec<&'a str>, s: &'a str) {
    let s = s.trim().trim_start_matches("- ").trim();
    if !s.is_empty() {
        out.push(s);
    }
}

/// Every date `s` names; a month and day without a year take the year nearest `today`.
pub fn dates_in(s: &str, today: Date) -> Vec<Date> {
    let mut out = Vec::new();
    let chars: Vec<char> = s.chars().collect();
    let num_at = |i: usize, max: usize| -> Option<(i32, usize)> {
        let digits: String = chars[i..].iter().take_while(|c| c.is_ascii_digit()).take(max + 1).collect();
        (!digits.is_empty() && digits.len() <= max).then(|| (digits.parse().unwrap_or(0), digits.len()))
    };
    let boundary = |i: usize| i == 0 || !chars[i - 1].is_ascii_alphanumeric();
    let mut i = 0;
    while i < chars.len() {
        if chars[i].is_ascii_digit() && boundary(i) {
            if let Some((y, 4)) = num_at(i, 4) {
                if chars.get(i + 4) == Some(&'-') {
                    if let (Some((m, 2)), true) = (num_at(i + 5, 2), chars.get(i + 7) == Some(&'-')) {
                        if let Some((d, 2)) = num_at(i + 8, 2) {
                            if let Ok(date) = Date::new(y as i16, m as i8, d as i8) {
                                out.push(date);
                            }
                            i += 10;
                            continue;
                        }
                    }
                }
                if chars.get(i + 4) == Some(&'年') {
                    if let Some((m, ml)) = num_at(i + 5, 2) {
                        if chars.get(i + 5 + ml) == Some(&'月') {
                            if let Some((d, dl)) = num_at(i + 6 + ml, 2) {
                                if chars.get(i + 6 + ml + dl) == Some(&'日') {
                                    if let Ok(date) = Date::new(y as i16, m as i8, d as i8) {
                                        out.push(date);
                                    }
                                    i += 7 + ml + dl;
                                    continue;
                                }
                            }
                        }
                    }
                }
            }
            if let Some((m, ml)) = num_at(i, 2) {
                if chars.get(i + ml) == Some(&'月') {
                    if let Some((d, dl)) = num_at(i + ml + 1, 2) {
                        if chars.get(i + ml + 1 + dl) == Some(&'日') {
                            if let Some(date) = nearest(m, d, today) {
                                out.push(date);
                            }
                            i += ml + 2 + dl;
                            continue;
                        }
                    }
                }
            }
        }
        if chars[i].is_ascii_alphabetic() && boundary(i) {
            let word: String = chars[i..].iter().take_while(|c| c.is_ascii_alphabetic()).collect();
            let lower = word.to_ascii_lowercase();
            let month = (0..12).find(|&m| lower == MONTHS[m] || lower == NAMES[m] || (m == 8 && lower == "sept"));
            if let Some(m) = month {
                let mut j = i + word.len();
                if chars.get(j) == Some(&'.') {
                    j += 1;
                }
                let gap = chars[j..].iter().take_while(|c| **c == ' ').count();
                if gap > 0 {
                    if let Some((d, dl)) = num_at(j + gap, 2) {
                        let after = j + gap + dl;
                        let year = (chars.get(after) == Some(&',') && chars.get(after + 1) == Some(&' '))
                            .then(|| num_at(after + 2, 4))
                            .flatten()
                            .filter(|(_, l)| *l == 4);
                        let date = match year {
                            Some((y, _)) => Date::new(y as i16, m as i8 + 1, d as i8).ok(),
                            None => nearest(m as i32 + 1, d, today),
                        };
                        if let Some(date) = date {
                            out.push(date);
                        }
                        i = after + year.map_or(0, |_| 6);
                        continue;
                    }
                }
            }
            i += word.len();
            continue;
        }
        i += 1;
    }
    out
}

fn nearest(month: i32, day: i32, today: Date) -> Option<Date> {
    [-1, 0, 1]
        .iter()
        .filter_map(|dy| Date::new(today.year() + dy, month as i8, day as i8).ok())
        .min_by_key(|d| (*d - today).get_days().abs())
}

/// The sentences whose every named date is before `today`, leaving out those kept on purpose.
pub fn past(text: &str, today: Date, kept: &[String]) -> Vec<String> {
    sentences(text)
        .into_iter()
        .filter(|s| !kept.iter().any(|k| k == s))
        .filter(|s| {
            let dates = dates_in(s, today);
            !dates.is_empty() && dates.iter().all(|d| *d < today)
        })
        .map(str::to_string)
        .collect()
}

/// `text` with each past sentence marked in place.
pub fn marked(text: &str, past: &[String]) -> String {
    let mut out = text.to_string();
    for s in past {
        if let Some(at) = out.find(s.as_str()) {
            out.insert_str(at + s.len(), MARK);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(s: &str) -> Date {
        s.parse().unwrap()
    }

    #[test]
    fn dates_are_read_in_every_form_and_a_bare_month_day_lands_nearest_today() {
        let today = d("2026-12-24");
        assert_eq!(dates_in("set 2026-10-19.", today), [d("2026-10-19")]);
        assert_eq!(dates_in("internal Nov 20, submit Nov 30", today), [d("2026-11-20"), d("2026-11-30")]);
        assert_eq!(dates_in("Form due (Jan 4), Mar 4 event", today), [d("2027-01-04"), d("2027-03-04")]);
        assert_eq!(dates_in("due September 3, 2027", today), [d("2027-09-03")]);
        assert_eq!(dates_in("締切は11月30日、2027年1月4日", today), [d("2026-11-30"), d("2027-01-04")]);
        assert_eq!(dates_in("May be later; Marching band; 30 Nov-ish; 2026", today), Vec::<Date>::new());
    }

    #[test]
    fn a_sentence_is_past_only_when_every_date_it_names_is() {
        let text = "Settled in. Two forms are separate — draft Nov 20, submit Nov 30. \
                    Fair: Nov 13 pre-review, Jan 8 entry.\n- Meeting on 2026-12-23\n- Exam on 2026-12-24";
        let today = d("2026-12-24");
        assert_eq!(
            past(text, today, &[]),
            ["Two forms are separate — draft Nov 20, submit Nov 30.", "Meeting on 2026-12-23"]
        );
        assert_eq!(past(text, today, &["Meeting on 2026-12-23".into()]).len(), 1);
    }

    #[test]
    fn a_semicolon_does_not_end_a_sentence() {
        assert_eq!(sentences("Home since Oct 11: school 08:30-15:02; work 18:00. Next."), ["Home since Oct 11: school 08:30-15:02; work 18:00.", "Next."]);
    }

    #[test]
    fn past_sentences_are_marked_in_place() {
        let text = "A. Submit Nov 30. C.";
        assert_eq!(marked(text, &["Submit Nov 30.".into()]), "A. Submit Nov 30. (dates passed) C.");
    }

    #[test]
    fn a_kept_sentence_is_remembered_until_its_text_changes() {
        let tmp = tempfile::tempdir().unwrap();
        let path = crate::context::standing_path(tmp.path(), "aki");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "Home since Oct 11. Submit Nov 30.\n").unwrap();
        keep_unsettled(tmp.path(), "aki", &["Home since Oct 11.".into(), "Gone Nov 1.".into()]).unwrap();
        assert_eq!(read_kept(tmp.path(), "aki"), ["Home since Oct 11."]);

        std::fs::write(&path, "Home since Oct 12. Submit Nov 30.\n").unwrap();
        keep_unsettled(tmp.path(), "aki", &[]).unwrap();
        assert_eq!(read_kept(tmp.path(), "aki"), Vec::<String>::new());
    }
}
