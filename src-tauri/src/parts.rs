//! Quizzes, flashcards and exams over a whole selection: cut the text into parts one
//! model call can take, share the question count among them, and drop repeats.

use crate::error::{Error, Result};
use serde_json::Value;

/// What one model call is given.
pub const PART_CHARS: usize = 18000;

/// A run of chunks small enough for one model call.
pub struct Part {
    /// The chunks it was built from, so that grading can read the same text again.
    pub ids: Vec<String>,
    pub text: String,
}

/// Cut `(chunk id, text)` pairs, in order, into parts of even size, none much over
/// `max` bytes and all of them together holding every chunk.
pub fn split(chunks: &[(String, String)], max: usize) -> Vec<Part> {
    let total: usize = chunks.iter().map(|c| c.1.len() + 2).sum();
    // Room to spare, because a part ends on a chunk boundary.
    let count = total.div_ceil(max - max / 10).max(1);
    let mut parts: Vec<Part> = Vec::new();
    let (mut offset, mut last) = (0, usize::MAX);
    for (id, text) in chunks {
        let index = offset * count / total.max(1);
        if index != last {
            parts.push(Part { ids: Vec::new(), text: String::new() });
            last = index;
        }
        let part = parts.last_mut().unwrap();
        part.ids.push(id.clone());
        part.text.push_str(text);
        part.text.push_str("\n\n");
        offset += text.len() + 2;
    }
    parts
}

/// Which of `parts` parts to ask, and how many of each kind of question to ask of each.
/// With more parts than questions, evenly spaced parts are asked for one question each.
/// The kinds are interleaved, so none of them comes from one end of the text only.
fn allocate(parts: usize, counts: &[u32]) -> Vec<(usize, Vec<u32>)> {
    let mut slots: Vec<(f64, usize)> = counts
        .iter()
        .enumerate()
        .flat_map(|(kind, &n)| (0..n).map(move |i| ((f64::from(i) + 0.5) / f64::from(n), kind)))
        .collect();
    slots.sort_by(|a, b| a.0.total_cmp(&b.0));
    let used = parts.min(slots.len());
    let mut plan: Vec<(usize, Vec<u32>)> =
        (0..used).map(|i| ((i * parts + parts / 2) / used, vec![0; counts.len()])).collect();
    for (i, (_, kind)) in slots.iter().enumerate() {
        plan[i * used / slots.len()].1[*kind] += 1;
    }
    plan
}

/// The words that tell one question from another. Negations and numbers stay.
fn key_words(question: &str) -> Vec<String> {
    const FILLER: [&str; 13] = [
        "a", "an", "the", "is", "are", "was", "were", "do", "does", "of", "which", "what", "following",
    ];
    question
        .to_lowercase()
        .split_whitespace()
        .map(|w| w.trim_matches(|c| ".,;:?!\"'()".contains(c)))
        .filter(|w| !w.is_empty() && !FILLER.contains(w))
        .map(String::from)
        .collect()
}

/// A model's reply as a list. Asked for one item, some send it without the brackets.
pub fn as_list(reply: Value) -> Result<Vec<Value>> {
    match reply {
        Value::Array(items) => Ok(items),
        item if item["q"].is_string() => Ok(vec![item]),
        _ => Err(Error::Other("model returned unstructured output; try again".into())),
    }
}

/// Give up on a model after this many failures in a row: a usage limit or a timeout
/// would only repeat, and each try can take minutes.
const FAILURES_IN_A_ROW: usize = 3;

/// Ask each chosen part for its share. The questions are shared evenly between the
/// `groups` (topics), then between each group's parts. `ask` gets a part and how many of
/// each kind to write, and returns the questions by kind. Returns them by kind, with a
/// note for the user when parts were skipped or failed or repeats were dropped.
pub fn generate(
    groups: &[Vec<Part>],
    counts: &[u32],
    mut ask: impl FnMut(&Part, &[u32]) -> Result<Vec<Vec<Value>>>,
) -> Result<(Vec<Vec<Value>>, Option<String>)> {
    let groups: Vec<&Vec<Part>> = groups.iter().filter(|g| !g.is_empty()).collect();
    let all: usize = groups.iter().map(|g| g.len()).sum();
    let plan: Vec<(&Part, Vec<u32>)> = allocate(groups.len(), counts)
        .into_iter()
        .flat_map(|(group, shares)| {
            let parts = groups[group];
            allocate(parts.len(), &shares).into_iter().map(|(i, shares)| (&parts[i], shares))
        })
        .collect();
    let mut found: Vec<Vec<Value>> = vec![Vec::new(); counts.len()];
    let mut seen: Vec<Vec<String>> = Vec::new();
    let (mut asked, mut failed, mut in_a_row, mut repeats) = (0, 0, 0, 0);
    let mut last_error = None;
    for (part, shares) in &plan {
        if in_a_row == FAILURES_IN_A_ROW {
            break;
        }
        asked += 1;
        let answer = match ask(part, shares) {
            Ok(answer) => answer,
            Err(e) => {
                failed += 1;
                in_a_row += 1;
                last_error = Some(e);
                continue;
            }
        };
        in_a_row = 0;
        for ((kind, items), &share) in found.iter_mut().zip(answer).zip(shares) {
            let mut kept = 0;
            for item in items {
                if kept == share {
                    break;
                }
                let words = key_words(item["q"].as_str().unwrap_or(""));
                if !words.is_empty() && seen.contains(&words) {
                    repeats += 1;
                    continue;
                }
                seen.push(words);
                kind.push(item);
                kept += 1;
            }
        }
    }
    if found.iter().all(Vec::is_empty) {
        return Err(last_error
            .unwrap_or_else(|| Error::Other("model produced no usable questions; try again".into())));
    }
    let mut notes = Vec::new();
    if plan.len() < all {
        notes.push(format!("sampled {} of {all} parts", plan.len()));
    }
    if failed > 0 {
        notes.push(format!("{failed} of {} parts failed", plan.len()));
    }
    if asked < plan.len() {
        notes.push(format!("{} not tried after repeated failures", plan.len() - asked));
    }
    if repeats > 0 {
        notes.push(format!("{repeats} repeats removed"));
    }
    Ok((found, (!notes.is_empty()).then(|| notes.join(", "))))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn chunks(n: usize, len: usize) -> Vec<(String, String)> {
        (0..n).map(|i| (i.to_string(), "x".repeat(len))).collect()
    }

    #[test]
    fn parts_hold_every_chunk_and_stay_small() {
        let parts = split(&chunks(100, 900), 18000);
        assert!(parts.len() > 4 && parts.iter().all(|p| p.text.len() <= 18000));
        let ids: Vec<String> = parts.iter().flat_map(|p| p.ids.clone()).collect();
        assert_eq!(ids, chunks(100, 900).into_iter().map(|c| c.0).collect::<Vec<_>>());
        assert_eq!(split(&chunks(3, 900), 18000).len(), 1);
        assert!(split(&[], 18000).is_empty());
    }

    #[test]
    fn counts_are_shared_between_parts() {
        let sums = |plan: &[(usize, Vec<u32>)]| {
            plan.iter().fold([0, 0], |t, p| [t[0] + p.1[0], t[1] + p.1[1]])
        };
        // few parts: all asked, and the shares add up per kind
        let plan = allocate(2, &[5, 2]);
        assert_eq!((plan.len(), sums(&plan)), (2, [5, 2]));
        // many parts: one question each, both kinds from both ends of the text
        let plan = allocate(30, &[10, 5]);
        assert_eq!((plan.len(), sums(&plan)), (15, [10, 5]));
        for third in [&plan[..5], &plan[10..]] {
            let [mcq, written] = sums(third);
            assert!(mcq > 0 && written > 0, "{plan:?}");
        }
        assert_eq!(allocate(30, &[3, 0]).iter().map(|p| p.0).collect::<Vec<_>>(), [5, 15, 25]);
    }

    #[test]
    fn a_small_topic_is_not_skipped() {
        let groups = [split(&chunks(600, 900), 18000), split(&[("small".into(), "s".into())], 18000)];
        let mut small = 0;
        generate(&groups, &[10], |part, shares| {
            small += if part.ids == ["small"] { shares[0] } else { 0 };
            Ok(vec![(0..shares[0]).map(|i| json!({"q": format!("{} {i}", part.ids[0])})).collect()])
        })
        .unwrap();
        assert_eq!(small, 5);
    }

    #[test]
    fn only_real_repeats_go() {
        let same = |a, b| key_words(a) == key_words(b);
        assert!(same("What is the powerhouse of a cell?", "Which is powerhouse of the cell"));
        assert!(!same("Which of these is a prokaryote?", "Which of these is not a prokaryote?"));
        assert!(!same("What is 2 + 3?", "What is 2 - 3?"));
        assert!(!same("Is the left atrium before the right?", "Is the right atrium before the left?"));
    }

    #[test]
    fn a_lone_item_is_a_list() {
        assert_eq!(as_list(json!({"q": "a"})).unwrap().len(), 1);
        assert_eq!(as_list(json!([{"q": "a"}, {"q": "b"}])).unwrap().len(), 2);
        assert!(as_list(json!({"error": "no"})).is_err());
    }

    #[test]
    fn repeats_and_failures() {
        let groups = [split(&chunks(100, 900), 18000)];
        let mut calls = 0;
        let (found, note) = generate(&groups, &[20], |_, shares| {
            calls += 1;
            if calls == 2 {
                return Err(Error::Other("boom".into()));
            }
            let mut items = vec![json!({"q": "What is a cell?"})];
            items.extend((0..shares[0]).map(|i| json!({"q": format!("Define term {calls} {i}")})));
            Ok(vec![items])
        })
        .unwrap();
        let cells = found[0].iter().filter(|q| q["q"] == "What is a cell?").count();
        assert_eq!(cells, 1);
        let note = note.unwrap();
        assert!(note.contains("parts failed") && note.contains("repeats removed"), "{note}");

        // a dead model is left alone after three tries
        let mut calls = 0;
        let all_fail = generate(&groups, &[20], |_, _| {
            calls += 1;
            Err(Error::Other("no key".into()))
        });
        assert!(all_fail.unwrap_err().to_string().contains("no key"));
        assert_eq!(calls, 3);
    }
}
