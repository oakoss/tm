//! The diffs a person reads: before tm writes a file it does not own alone,
//! and of a long text someone rewrote.

use std::fmt::Write as _;
use std::ops::Range;

use similar::{DiffTag, TextDiff};

use crate::output::printable;

/// The lines `before` lost, after a `-`, and `after` gained, after a `+`, with
/// `…` between places apart. A line mostly kept is given once, after a `~`, as
/// [`reworded`] marks it.
pub(crate) fn rewritten(before: &str, after: &str) -> Vec<String> {
    let (before, after): (Vec<&str>, Vec<&str>) =
        (before.lines().collect(), after.lines().collect());
    let places = changes(&before, &after, 0)
        .into_iter()
        .map(|(lost, gained)| {
            let (lost, gained) = (&before[lost], &after[gained]);
            // Lines pair up only when as many went as came.
            if lost.len() == gained.len() {
                let pairs = lost.iter().zip(gained);
                let reworded: Option<Vec<String>> =
                    pairs.map(|(old, new)| reworded(old, new)).collect();
                if let Some(lines) = reworded {
                    return marked('~', &lines);
                }
            }
            [marked('-', lost), marked('+', gained)].concat()
        });
    places.collect::<Vec<_>>().join(&"…".to_owned())
}

fn marked(mark: char, lines: &[impl std::fmt::Display]) -> Vec<String> {
    let lines = lines.iter();
    lines
        .map(|line| printable(&format!("{mark}{line}")))
        .collect()
}

/// Where `old` and `new` differ, in order; places with no more than `apart`
/// kept between them are one.
fn changes(old: &[&str], new: &[&str], apart: usize) -> Vec<(Range<usize>, Range<usize>)> {
    let mut changes: Vec<(Range<usize>, Range<usize>)> = Vec::new();
    // Counted from the lengths: where a loss and a gain meet, an op can start
    // before the end of the one ahead of it.
    let (mut at_old, mut at_new) = (0, 0);
    for op in TextDiff::from_slices(old, new).ops() {
        let (from_old, from_new) = (at_old, at_new);
        at_old += op.old_range().len();
        at_new += op.new_range().len();
        if op.tag() == DiffTag::Equal {
            continue;
        }
        match changes.last_mut() {
            Some((lost, gained)) if from_old - lost.end <= apart => {
                (lost.end, gained.end) = (at_old, at_new);
            }
            _ => changes.push((from_old..at_old, from_new..at_new)),
        }
    }
    changes
}

/// `before` turned into `after` with `[-words lost-]` and `{+words gained+}`
/// marked in place, as `git diff --word-diff` does, and long stretches between
/// them cut short; `None` when less than half of it was kept, or for a line
/// too long to compare by the word: 20,000 words with none kept took 3 s.
fn reworded(before: &str, after: &str) -> Option<String> {
    let (old, new): (Vec<&str>, Vec<&str>) =
        (before.split(' ').collect(), after.split(' ').collect());
    if old.len().max(new.len()) > 2_000 {
        return None;
    }
    // Changes a word or two apart read better as one.
    let changes = changes(&old, &new, 2);
    let lost: usize = changes.iter().map(|(old, _)| old.len()).sum();
    if (old.len() - lost) * 2 < old.len().max(new.len()) {
        return None;
    }
    let mut parts = Vec::new();
    let mut from = 0;
    for (n, (lost, gained)) in changes.into_iter().enumerate() {
        parts.extend(kept(&new[from..gained.start], n > 0, true));
        let mut part = String::new();
        if !lost.is_empty() {
            let _ = write!(part, "[-{}-]", old[lost].join(" "));
        }
        if !gained.is_empty() {
            let _ = write!(part, "{{+{}+}}", new[gained.clone()].join(" "));
        }
        parts.push(part);
        from = gained.end;
    }
    parts.extend(kept(&new[from..], true, false));
    Some(parts.join(" "))
}

/// Words kept between changes: those near one, `…` for the rest, and `None`
/// for no words.
fn kept(words: &[&str], after_one: bool, before_one: bool) -> Option<String> {
    const NEAR: usize = 5;
    let (first, last) = (
        if after_one { NEAR } else { 0 },
        if before_one { NEAR } else { 0 },
    );
    if words.len() <= first + last + 1 {
        return (!words.is_empty()).then(|| words.join(" "));
    }
    let near = [&words[..first], &["…"], &words[words.len() - last..]];
    Some(near.concat().join(" "))
}

/// `before` turned into `after` as a unified diff of one hunk without
/// context, which is all tm's writes need; `None` is a file tm creates.
pub(crate) fn unified(file: &str, before: Option<&str>, after: &str) -> String {
    let old = before.map_or_else(|| "/dev/null".to_owned(), |_| format!("a/{file}"));
    let (before, after): (Vec<&str>, Vec<&str>) = (
        before.unwrap_or_default().lines().collect(),
        after.lines().collect(),
    );
    let same_start = before
        .iter()
        .zip(&after)
        .take_while(|(a, b)| a == b)
        .count();
    let same_end = before[same_start..]
        .iter()
        .rev()
        .zip(after[same_start..].iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    let removed = &before[same_start..before.len() - same_end];
    let added = &after[same_start..after.len() - same_end];
    // As `git diff -U0` writes them: an empty side names the line it follows,
    // and a count of one is left out.
    let range = |count: usize| match count {
        0 => format!("{same_start},0"),
        1 => format!("{}", same_start + 1),
        _ => format!("{},{count}", same_start + 1),
    };
    let mut out = format!(
        "--- {old}\n+++ b/{file}\n@@ -{} +{} @@\n",
        range(removed.len()),
        range(added.len())
    );
    for line in removed {
        let _ = writeln!(out, "-{line}");
    }
    for line in added {
        let _ = writeln!(out, "+{line}");
    }
    out
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::{changes, rewritten, unified};

    #[test]
    fn a_rewrite_gives_what_went_and_came_with_places_apart() {
        assert_eq!(
            rewritten("a\nold\nz\ny", "a\nnew\nnewer\nz\ny\nend\n"),
            ["-old", "+new", "+newer", "…", "+end"]
        );
        assert_eq!(rewritten("a\nb", "a\nb\n"), [""; 0]);
        assert_eq!(rewritten("gone\nkept", "kept"), ["-gone"]);
        assert_eq!(rewritten("x", "\u{1b}[2J"), ["-x", "+\\u{1b}[2J"]);
    }

    #[test]
    fn a_line_mostly_kept_is_given_once_with_its_words_marked() {
        let long = "one two three four five six seven eight nine ten eleven twelve thirteen";
        let start = format!("Start here: {long}");
        assert_eq!(
            rewritten(&start, &format!("Begin here: {long}")),
            ["~[-Start-]{+Begin+} here: one two three four …"]
        );
        assert_eq!(
            rewritten(&start, &format!("{start} end")),
            ["~… nine ten eleven twelve thirteen {+end+}"]
        );
        // Kept words between two changes are cut only when many.
        assert_eq!(
            rewritten(&format!("a {long} b"), &format!("A {long} B")),
            ["~[-a-]{+A+} one two three four five … nine ten eleven twelve thirteen [-b-]{+B+}"]
        );
        // Two changes a word apart read as one.
        assert_eq!(
            rewritten("k k k k a x b k", "k k k k c x d k"),
            ["~k k k k [-a x b-]{+c x d+} k"]
        );
        let huge = "w ".repeat(2_000);
        let whole = [format!("-{huge}a"), format!("+{huge}b")];
        assert_eq!(rewritten(&whole[0][1..], &whole[1][1..]), whole);
        // Half kept is enough, and less is not.
        assert_eq!(rewritten("a b", "a c"), ["~a [-b-]{+c+}"]);
        assert_eq!(rewritten("a b c", "a d e"), ["-a b c", "+a d e"]);
        // Lines pair up only when each is mostly kept, one for one.
        assert_eq!(
            rewritten("a b\nx y", "a c\nq r"),
            ["-a b", "-x y", "+a c", "+q r"]
        );
        assert_eq!(rewritten("a b", "a c\na d"), ["-a b", "+a c", "+a d"]);
    }

    proptest! {
        #[test]
        fn what_is_not_marked_is_in_both(
            old in prop::collection::vec(0_u8..4, 0..24),
            new in prop::collection::vec(0_u8..4, 0..24),
            apart in 0_usize..3,
        ) {
            const WORDS: [&str; 4] = ["a", "b", "c", "d"];
            let words = |picks: &[u8]| -> Vec<&str> {
                picks.iter().map(|&pick| WORDS[usize::from(pick)]).collect()
            };
            let (old, new) = (words(&old), words(&new));
            let (mut from_old, mut from_new) = (0, 0);
            let mut first = true;
            for (lost, gained) in changes(&old, &new, apart) {
                prop_assert_eq!(&old[from_old..lost.start], &new[from_new..gained.start]);
                prop_assert!(first || lost.start - from_old > apart);
                prop_assert!(!lost.is_empty() || !gained.is_empty());
                (from_old, from_new, first) = (lost.end, gained.end, false);
            }
            prop_assert_eq!(&old[from_old..], &new[from_new..]);
        }
    }

    #[test]
    fn one_hunk_names_where_it_goes() {
        assert_eq!(
            unified("f", None, "a\nb\n"),
            "--- /dev/null\n+++ b/f\n@@ -0,0 +1,2 @@\n+a\n+b\n"
        );
        assert_eq!(
            unified("f", Some("a\nold\nz\n"), "a\nnew\nz\n"),
            "--- a/f\n+++ b/f\n@@ -2 +2 @@\n-old\n+new\n"
        );
        assert_eq!(
            unified("f", Some("a\n"), "a\n\nb\n"),
            "--- a/f\n+++ b/f\n@@ -1,0 +2,2 @@\n+\n+b\n"
        );
        assert_eq!(
            unified("f", Some(""), "b\n"),
            "--- a/f\n+++ b/f\n@@ -0,0 +1 @@\n+b\n"
        );
    }
}
