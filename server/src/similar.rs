//! Near-duplicate titles, shared by the save guards and the tidy-up chores.

/// Shorter folded titles must match exactly.
const MIN_CHARS: usize = 6;

/// Letters and digits only, lowercased, single-spaced.
pub fn folded(title: &str) -> String {
    title
        .chars()
        .map(|c| if c.is_alphanumeric() { c.to_lowercase().next().unwrap_or(c) } else { ' ' })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn edits(a: &[char], b: &[char]) -> usize {
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.iter().enumerate() {
        let mut prev = row[0];
        row[0] = i + 1;
        for (j, cb) in b.iter().enumerate() {
            let next = (prev + usize::from(ca != cb)).min(row[j] + 1).min(row[j + 1] + 1);
            prev = row[j + 1];
            row[j + 1] = next;
        }
    }
    row[b.len()]
}

/// Words that name a part rather than describe it: any with a digit, and single characters.
fn labels(s: &[char]) -> Vec<String> {
    let s: String = s.iter().collect();
    s.split(' ').filter(|w| w.chars().count() == 1 || w.chars().any(char::is_numeric)).map(str::to_string).collect()
}

/// Folded titles alike to at least `pct` percent of the longer one's characters.
/// Titles naming different parts ("chapter 3" and "chapter 4", "unit 2" and
/// "unit 2b", "part a" and "part b") are never alike.
pub fn near_folded(a: &[char], b: &[char], pct: u32) -> bool {
    if a.is_empty() || b.is_empty() {
        return false;
    }
    if a == b {
        return true;
    }
    let longest = a.len().max(b.len());
    if a.len().min(b.len()) < MIN_CHARS || labels(a) != labels(b) {
        return false;
    }
    let allowed = longest * (100 - pct.min(100) as usize) / 100;
    a.len().abs_diff(b.len()) <= allowed && edits(a, b) <= allowed
}

pub fn near(a: &str, b: &str, pct: u32) -> bool {
    let (a, b): (Vec<char>, Vec<char>) = (folded(a).chars().collect(), folded(b).chars().collect());
    near_folded(&a, &b, pct)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn small_slips_match_and_numbered_parts_do_not() {
        assert!(near("Write the lab report", "write the lab-report!", 80));
        assert!(near("Call the dentist", "Call teh dentist", 80));
        assert!(near("レポートを書く", "レポートをかく", 70));
        assert!(!near("Read chapter 3", "Read chapter 4", 80));
        assert!(!near("Unit 2", "Unit 2b", 80));
        assert!(!near("Essay part A", "Essay part B", 80));
        assert!(!near("第3章を読む", "第4章を読む", 70));
        assert!(!near("Buy milk", "Buy more milk", 80));
        assert!(!near("Email", "Emails", 80), "short titles match only exactly");
        assert!(near("Email", "email!", 80));
        assert!(!near("", "", 80));
    }
}
