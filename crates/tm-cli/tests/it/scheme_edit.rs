//! `tm scheme edit` is a person's: anyone else is refused before an editor
//! opens.

use std::process::Stdio;

use crate::support::{Scratch, agent, initialized, jace, text};

#[test]
fn no_editor_opens_for_anyone_but_a_person_at_a_terminal() {
    let scratch = Scratch::new();
    let (repo, store, _) = initialized(&scratch);
    drop(store);
    let opened = scratch.0.join("opened");
    let editor = format!("touch '{}'; true", opened.display());
    let runs = [
        (
            "a script",
            jace(&scratch, &repo, &["scheme", "edit"]),
            "a person at a terminal",
        ),
        (
            "an Agent",
            agent(&scratch, &repo, "claude", &["scheme", "edit"]),
            "an Agent previews a Scheme change with tm scheme check FILE",
        ),
    ];
    for (who, mut command, said) in runs {
        let out = command
            .env("VISUAL", &editor)
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(2), "{who}: {out:?}");
        assert!(text(&out.stderr).contains(said), "{who}: {out:?}");
        assert!(!opened.exists(), "{who} opened an editor");
    }
    assert!(!repo.join(".config/tm/scheme.toml").exists());
}
