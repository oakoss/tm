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

/// Unchanged lines shown on each side of a change in a file.
const CONTEXT: usize = 3;

/// `before` turned into `after` as `git diff` shows it and `git apply` takes
/// it; `None` is a file tm creates.
pub(crate) fn unified(file: &str, before: Option<&str>, after: &str) -> String {
    let from = before.map_or_else(|| "/dev/null".to_owned(), |_| format!("a/{file}"));
    let hunks = hunks(before.unwrap_or_default(), after);
    format!("--- {from}\n+++ b/{file}\n{hunks}")
}

/// [`unified`] for a `file` holding `before` that tm deletes.
pub(crate) fn deleted(file: &str, before: &str) -> String {
    format!("--- a/{file}\n+++ /dev/null\n{}", hunks(before, ""))
}

fn hunks(before: &str, after: &str) -> String {
    let mut out = String::new();
    // Each line with its break, so one that comes or goes is a change.
    let (old, new): (Vec<&str>, Vec<&str>) = (
        before.split_inclusive('\n').collect(),
        after.split_inclusive('\n').collect(),
    );
    let places = changes(&old, &new);
    // Two places whose context would meet share a hunk.
    for hunk in places.chunk_by(|(lost, _), (next, _)| next.start - lost.end <= 2 * CONTEXT) {
        let ((lost, gained), (last_lost, last_gained)) = (&hunk[0], &hunk[hunk.len() - 1]);
        let lead = lost.start.min(CONTEXT);
        let trail = (old.len() - last_lost.end).min(CONTEXT);
        let shown = lost.start - lead..last_lost.end + trail;
        let _ = writeln!(
            out,
            "@@ -{} +{} @@",
            range(&shown),
            range(&(gained.start - lead..last_gained.end + trail))
        );
        let mut at = shown.start;
        for (lost, gained) in hunk {
            put(&mut out, ' ', &old[at..lost.start]);
            put(&mut out, '-', &old[lost.clone()]);
            put(&mut out, '+', &new[gained.clone()]);
            at = lost.end;
        }
        put(&mut out, ' ', &old[at..shown.end]);
    }
    out
}

/// `lines` as a hunk's header gives them: an empty range names the line it
/// follows, and a count of one is left out.
fn range(lines: &Range<usize>) -> String {
    match lines.len() {
        0 => format!("{},0", lines.start),
        1 => format!("{}", lines.start + 1),
        count => format!("{},{count}", lines.start + 1),
    }
}

fn put(out: &mut String, mark: char, lines: &[&str]) {
    for line in lines {
        let _ = write!(out, "{mark}{line}");
        if !line.ends_with('\n') {
            out.push_str("\n\\ No newline at end of file\n");
        }
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::{changes, deleted, joined, rewritten, unified};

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
    fn a_files_diff_shows_only_what_changed_and_the_lines_around_it() {
        let hunks = |before, after| {
            let shown = unified("f", Some(before), after);
            shown.strip_prefix("--- a/f\n+++ b/f\n").unwrap().to_owned()
        };
        assert_eq!(
            unified("f", None, "a\nb\n"),
            "--- /dev/null\n+++ b/f\n@@ -0,0 +1,2 @@\n+a\n+b\n"
        );
        assert_eq!(
            deleted("f", "a\nb\n"),
            "--- a/f\n+++ /dev/null\n@@ -1,2 +0,0 @@\n-a\n-b\n"
        );
        assert_eq!(
            hunks("a\nold\nz\n", "a\nnew\nz\n"),
            "@@ -1,3 +1,3 @@\n a\n-old\n+new\n z\n"
        );
        assert_eq!(hunks("", "b\n"), "@@ -0,0 +1 @@\n+b\n");
        assert_eq!(hunks("b\n", ""), "@@ -1 +0,0 @@\n-b\n");
        // Six unchanged lines between two edits are context, seven are not.
        assert_eq!(
            hunks("a\n1\n2\n3\n4\n5\n6\nz\n", "A\n1\n2\n3\n4\n5\n6\nZ\n"),
            "@@ -1,8 +1,8 @@\n-a\n+A\n 1\n 2\n 3\n 4\n 5\n 6\n-z\n+Z\n"
        );
        assert_eq!(
            hunks(
                "a\n1\n2\n3\n4\n5\n6\n7\nz\n",
                "A\nB\n1\n2\n3\n4\n5\n6\n7\nZ\n"
            ),
            "@@ -1,4 +1,5 @@\n-a\n+A\n+B\n 1\n 2\n 3\n@@ -6,4 +7,4 @@\n 5\n 6\n 7\n-z\n+Z\n"
        );
        let none = "\\ No newline at end of file\n";
        assert_eq!(
            hunks("a\nb", "a\nb\n"),
            format!("@@ -1,2 +1,2 @@\n a\n-b\n{none}+b\n")
        );
        assert_eq!(
            hunks("a\nb", "A\nb"),
            format!("@@ -1,2 +1,2 @@\n-a\n+A\n b\n{none}")
        );
        assert_eq!(
            hunks("a\r\nb\n", "a\r\nb"),
            format!("@@ -1,2 +1,2 @@\n a\r\n-b\n+b\n{none}")
        );
    }

    /// `after` as git makes it of `before` and the diff a person was shown.
    fn applied(before: &str, after: &str) -> String {
        let dir = std::env::temp_dir().join(format!("tm-diff-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("f"), before).unwrap();
        let diff = unified("f", Some(before), after);
        std::fs::write(dir.join("p"), &diff).unwrap();
        // A person's own `core.autocrlf` would have git rewrite line endings.
        let crlf = ["-c", "core.autocrlf=false"];
        let apply = ["apply", "--whitespace=nowarn", "p"];
        let git = crate::git::output(&dir, &[&crlf[..], &apply].concat()).unwrap();
        // A file emptied is one git deletes.
        let made = std::fs::read_to_string(dir.join("f")).unwrap_or_default();
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(git.status.success(), "{diff}\n{git:?}");
        made
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(64))]
        #[test]
        fn git_applies_a_files_diff(
            before in "([ab]\r?\n){1,24}[ab]?",
            edits in prop::collection::vec((0_usize..24, "([abc]\r?\n)?"), 1..5),
            unbroken in any::<bool>(),
        ) {
            let mut lines: Vec<&str> = before.split_inclusive('\n').collect();
            for (at, line) in &edits {
                let at = at % lines.len();
                lines[at] = line.as_str();
            }
            let after = lines.concat();
            let after = if unbroken { after.trim_end() } else { &after };
            prop_assume!(before != after);
            prop_assert_eq!(applied(&before, after), after);
        }
    }
}
