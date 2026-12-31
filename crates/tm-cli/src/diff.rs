//! The diffs a person reads: before tm writes a file it does not own alone,
//! and of a long text someone rewrote.

use std::fmt::Write as _;
use std::ops::Range;

use similar::{DiffTag, TextDiff};

use crate::output::printable;

/// The lines `before` lost, after a `-`, and `after` gained, after a `+`, with
/// `…` between places apart. A line mostly kept is given once, after a `~`, as
/// [`reworded`] marks it. Texts that differ are never given as no change.
pub(crate) fn rewritten(before: &str, after: &str) -> Vec<String> {
    let (old, new) = (lines(before), lines(after));
    if old == new && before != after {
        return vec!["(the final line break changed)".to_owned()];
    }
    let places = changes(&old, &new).into_iter().map(|(lost, gained)| {
        let (lost, gained) = (&old[lost], &new[gained]);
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

/// A `\r` stays on its line, where [`printable`] shows it.
fn lines(text: &str) -> Vec<&str> {
    if text.is_empty() {
        return Vec::new();
    }
    text.strip_suffix('\n')
        .unwrap_or(text)
        .split('\n')
        .collect()
}

fn marked(mark: char, lines: &[impl std::fmt::Display]) -> Vec<String> {
    let lines = lines.iter();
    lines
        .map(|line| printable(&format!("{mark}{line}")))
        .collect()
}

/// What went, as a range of the old, and what came there, as one of the new.
type Place = (Range<usize>, Range<usize>);

/// Where `old` and `new` differ, in order.
fn changes(old: &[&str], new: &[&str]) -> Vec<Place> {
    let mut places = Vec::new();
    // Counted from the lengths: where a loss and a gain meet, an op can start
    // before the end of the one ahead of it.
    let (mut at_old, mut at_new) = (0, 0);
    for op in TextDiff::from_slices(old, new).ops() {
        let (from_old, from_new) = (at_old, at_new);
        at_old += op.old_range().len();
        at_new += op.new_range().len();
        if op.tag() != DiffTag::Equal {
            places.push((from_old..at_old, from_new..at_new));
        }
    }
    joined(places, 0)
}

/// `places` with those no more than `apart` from the one before made one.
fn joined(places: Vec<Place>, apart: usize) -> Vec<Place> {
    let mut joined: Vec<Place> = Vec::new();
    for (lost, gained) in places {
        match joined.last_mut() {
            Some((old, new)) if lost.start - old.end <= apart => {
                (old.end, new.end) = (lost.end, gained.end);
            }
            _ => joined.push((lost, gained)),
        }
    }
    joined
}

/// Words shown on each side of a change.
const NEAR: usize = 5;

/// `before` turned into `after` with `[-words lost-]` and `{+words gained+}`
/// marked in place, as `git diff --word-diff` does, and long stretches between
/// them cut short; `None` when less than half of its words were kept, where
/// only spaces came or went, which the marks would miscount, or for a line too
/// long to compare by the word: 20,000 words with none kept took 3 s.
fn reworded(before: &str, after: &str) -> Option<String> {
    let (old, new): (Vec<&str>, Vec<&str>) =
        (before.split(' ').collect(), after.split(' ').collect());
    if old.len().max(new.len()) > 2_000 {
        return None;
    }
    // Two spaces together hold an empty word.
    let words = |line: &[&str]| line.iter().filter(|word| !word.trim().is_empty()).count();
    let places = changes(&old, &new);
    let lost: usize = places
        .iter()
        .map(|(lost, _)| words(&old[lost.clone()]))
        .sum();
    if (words(&old) - lost) * 2 < words(&old).max(words(&new)) {
        return None;
    }
    let blank = |line: &[&str]| !line.is_empty() && words(line) == 0;
    if (places.iter())
        .any(|(lost, gained)| blank(&old[lost.clone()]) || blank(&new[gained.clone()]))
    {
        return None;
    }
    // Changes a word or two apart read better as one.
    let places = joined(places, 2);
    let mut parts = Vec::new();
    let (mut from, mut near) = (0, 0);
    for (lost, gained) in places {
        parts.extend(kept(&new[from..gained.start], near, NEAR));
        let mut part = String::new();
        if !lost.is_empty() {
            let _ = write!(part, "[-{}-]", old[lost].join(" "));
        }
        if !gained.is_empty() {
            let _ = write!(part, "{{+{}+}}", new[gained.clone()].join(" "));
        }
        parts.push(part);
        (from, near) = (gained.end, NEAR);
    }
    parts.extend(kept(&new[from..], near, 0));
    Some(parts.join(" "))
}

/// The `first` and `last` of the words kept, with `…` for more than one
/// between, or `None` for no words.
fn kept(words: &[&str], first: usize, last: usize) -> Option<String> {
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

    use super::{changes, joined, rewritten, unified};

    #[test]
    fn a_rewrite_gives_what_went_and_came_with_places_apart() {
        assert_eq!(
            rewritten("a\nold\nz\ny", "a\nnew\nnewer\nz\ny\nend\n"),
            ["-old", "+new", "+newer", "…", "+end"]
        );
        assert_eq!(rewritten("gone\nkept", "kept"), ["-gone"]);
        assert_eq!(rewritten("x", ""), ["-x"]);
        assert_eq!(rewritten("x", "\u{1b}[2J"), ["-x", "+\\u{1b}[2J"]);
        assert_eq!(
            rewritten("a \u{1b}", "b \u{1b}"),
            ["~[-a-]{+b+} \\u{1b}"],
            "escaped where marked too"
        );
    }

    #[test]
    fn a_change_no_line_shows_is_still_told() {
        let last = "(the final line break changed)";
        assert_eq!(rewritten("a\nb", "a\nb\n"), [last]);
        assert_eq!(rewritten("a\nb", "a\r\nb"), ["-a", "+a\\r"]);
        assert_eq!(rewritten("a", "a\n\n"), ["+"], "a blank line");
        // The marks would miscount spaces, so both lines are given whole.
        assert_eq!(
            rewritten("    - a b", "  - a b"),
            ["-    - a b", "+  - a b"]
        );
        assert_eq!(rewritten("a b", "a  b"), ["-a b", "+a  b"]);
        assert_eq!(
            rewritten("a b c d", "a  b  c d"),
            ["-a b c d", "+a  b  c d"],
            "two of them near each other"
        );
    }

    #[test]
    fn a_line_is_mostly_kept_by_its_words() {
        // Half is enough, and less is not, against the longer line.
        assert_eq!(rewritten("a b", "a c"), ["~a [-b-]{+c+}"]);
        assert_eq!(rewritten("a b c", "a d e"), ["-a b c", "+a d e"]);
        assert_eq!(rewritten("a b", "a b c d e"), ["-a b", "+a b c d e"]);
        assert_eq!(rewritten("a b c d e", "a b"), ["-a b c d e", "+a b"]);
        // An indent is no word.
        assert_eq!(
            rewritten("        return total;", "        raise error;"),
            ["-        return total;", "+        raise error;"]
        );
        // Words kept between two changes shown as one still count.
        assert_eq!(
            rewritten("start old keep same new end", "start one keep same two end"),
            ["~start [-old keep same new-]{+one keep same two+} end"]
        );
        // Too long to compare by the word, on either side.
        let words = |n: usize, last: &str| format!("{}{last}", "w ".repeat(n - 1));
        let whole = |old: &str, new: &str| [format!("-{old}"), format!("+{new}")];
        for (old, new) in [(1_500, 2_001), (2_001, 1_500)] {
            let (old, new) = (words(old, "a"), words(new, "b"));
            assert_eq!(rewritten(&old, &new), whole(&old, &new));
        }
        let most = rewritten(&words(2_000, "a"), &words(2_000, "b"));
        assert_eq!(most, ["~… w w w w w [-a-]{+b+}"]);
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
        assert_eq!(rewritten("a b c d", "a b d"), ["~a b [-c-] d"]);
        // One word is never cut to `…`.
        assert_eq!(
            rewritten("a 1 2 3 4 5 6", "b 1 2 3 4 5 6"),
            ["~[-a-]{+b+} 1 2 3 4 5 6"]
        );
        assert_eq!(
            rewritten("a 1 2 3 4 5 6 7", "b 1 2 3 4 5 6 7"),
            ["~[-a-]{+b+} 1 2 3 4 5 …"]
        );
        // Two changes up to two words apart read as one.
        assert_eq!(
            rewritten("k k k k a x y b k k", "k k k k c x y d k k"),
            ["~k k k k [-a x y b-]{+c x y d+} k k"]
        );
        assert_eq!(
            rewritten("k k k k a x y z b k k", "k k k k c x y z d k k"),
            ["~k k k k [-a-]{+c+} x y z [-b-]{+d+} k k"]
        );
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
            for (lost, gained) in joined(changes(&old, &new), apart) {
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
