//! Fuzzy matching for pickers: a query's letters must appear in order in the
//! text, and closer, word-starting runs of them score higher.
//!
//! The query splits at spaces into words that must all match, in any order.
//! A query with a capital letter matches case exactly (smart case).

/// Points for each matched char, and what earns more or costs some.
const MATCH: i64 = 16;
const START_OF_WORD: i64 = 10;
const CONSECUTIVE: i64 = 8;
const FIRST_CHAR: i64 = 8;
const GAP: i64 = 1;

fn word_start(text: &[char], i: usize) -> bool {
    match i.checked_sub(1).map(|p| text[p]) {
        None => true,
        Some(prev) => {
            matches!(prev, '/' | '\\' | '_' | '-' | '.' | ' ' | ':')
                || (prev.is_lowercase() && text[i].is_uppercase())
                || (!prev.is_ascii_digit() && text[i].is_ascii_digit())
        }
    }
}

/// Scores one query word against `text`: the best placement of its chars, in
/// order, and those positions. Dynamic programming over (query char, text
/// position), linear in the text for each query char.
fn score_word(word: &[char], text: &[char], exact_case: bool) -> Option<(i64, Vec<usize>)> {
    let eq = |a: char, b: char| {
        if exact_case {
            a == b
        } else {
            a.to_lowercase().eq(b.to_lowercase())
        }
    };
    let n = text.len();
    if word.is_empty() {
        return Some((0, Vec::new()));
    }
    if word.len() > n {
        return None;
    }
    let bonus =
        |j: usize| MATCH + if word_start(text, j) { START_OF_WORD } else { 0 } + if j == 0 { FIRST_CHAR } else { 0 };
    const NONE: i64 = i64::MIN / 4;
    // best[j]: the best score with the current query char at text position j;
    // from[i][j]: where query char i - 1 sat for that score.
    let mut best: Vec<i64> = (0..n)
        .map(|j| if eq(text[j], word[0]) { bonus(j) } else { NONE })
        .collect();
    let mut from: Vec<Vec<usize>> = vec![vec![0; n]];
    for &q in &word[1..] {
        let mut next = vec![NONE; n];
        let mut back = vec![0; n];
        // The best earlier position k < j - 1, kept as best[k] + GAP * k so the
        // gap cost GAP * (j - k - 1) comes off at the end.
        let mut run: (i64, usize) = (NONE, 0);
        for j in 1..n {
            if j >= 2 && best[j - 2] > NONE {
                let v = best[j - 2] + GAP * (j as i64 - 2);
                if v > run.0 {
                    run = (v, j - 2);
                }
            }
            if !eq(text[j], q) {
                continue;
            }
            let near = (best[j - 1] > NONE).then(|| best[j - 1] + CONSECUTIVE);
            let far = (run.0 > NONE).then(|| run.0 - GAP * (j as i64 - 1));
            let (v, k) = match (near, far) {
                (Some(a), Some(b)) if b > a => (b, run.1),
                (Some(a), _) => (a, j - 1),
                (None, Some(b)) => (b, run.1),
                (None, None) => continue,
            };
            next[j] = v + bonus(j);
            back[j] = k;
        }
        best = next;
        from.push(back);
    }
    // The best end; the earliest of equal ones.
    let (mut end, mut score) = (0, NONE);
    for (j, &s) in best.iter().enumerate() {
        if s > score {
            (end, score) = (j, s);
        }
    }
    if score <= NONE {
        return None;
    }
    let mut positions = vec![end];
    for i in (1..word.len()).rev() {
        let at = *positions.last().expect("not empty");
        positions.push(from[i][at]);
    }
    positions.reverse();
    Some((score, positions))
}

/// The score of `text` for `query` and the char positions to highlight, or
/// `None` when it doesn't match. An empty query matches everything with 0.
pub fn score(query: &str, text: &str) -> Option<(i64, Vec<usize>)> {
    let exact_case = query.chars().any(char::is_uppercase);
    let text: Vec<char> = text.chars().collect();
    let mut total = 0;
    let mut positions = Vec::new();
    for word in query.split_whitespace() {
        let word: Vec<char> = word.chars().collect();
        let (s, p) = score_word(&word, &text, exact_case)?;
        total += s;
        positions.extend(p);
    }
    positions.sort_unstable();
    positions.dedup();
    // Shorter texts win ties: the query covers more of them.
    Some((total - (text.len() as i64) / 8, positions))
}

/// Indices of `items` that match `query`, best first, each with its highlights.
/// Equal scores keep the items' order.
pub fn filter<'a>(query: &str, items: impl Iterator<Item = &'a str>) -> Vec<(usize, Vec<usize>)> {
    let mut hits: Vec<(i64, usize, Vec<usize>)> = items
        .enumerate()
        .filter_map(|(i, text)| score(query, text).map(|(s, p)| (s, i, p)))
        .collect();
    if !query.trim().is_empty() {
        hits.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    }
    hits.into_iter().map(|(_, i, p)| (i, p)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn best<'a>(query: &str, items: &[&'a str]) -> Vec<&'a str> {
        filter(query, items.iter().copied())
            .into_iter()
            .map(|(i, _)| items[i])
            .collect()
    }

    #[test]
    fn in_order_and_smart_case() {
        assert!(score("abc", "a_b_c").is_some());
        assert!(score("cba", "a_b_c").is_none());
        assert!(score("ABC", "abc").is_none());
        assert!(score("abc", "ABC").is_some());
        assert_eq!(score("", "anything").map(|s| s.1), Some(vec![]));
    }

    #[test]
    fn word_starts_and_runs_rank_first() {
        let items = ["src/main.rs", "src/syntax/mod.rs", "tests/main_test.rs"];
        assert_eq!(best("main", &items)[0], "src/main.rs");
        assert_eq!(best("synmod", &items)[0], "src/syntax/mod.rs");
        assert_eq!(best("sm", &items)[0], "src/main.rs");
        // Each word must match somewhere.
        assert_eq!(best("rs test", &items), ["tests/main_test.rs"]);
    }

    #[test]
    fn highlights_prefer_word_starts() {
        let (_, p) = score("fb", "foo/bar").unwrap();
        assert_eq!(p, [0, 4]);
        let (_, p) = score("ed", "src/editor.rs").unwrap();
        assert_eq!(p, [4, 5]);
    }
}
