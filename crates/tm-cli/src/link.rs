//! `tm link` and `tm unlink`: a Link written or removed from either end.

use serde_json::json;
use tm_core::scheme::{Scheme, is_id};
use tm_store::{Direction, StoreError};
use uuid::Uuid;

use crate::error::CliError;
use crate::fields::quoted;
use crate::here::{self, Here};
use crate::output::Output;

/// The one of `names` that begins with what was `typed`, such as `relates to`
/// for `related`; none for two or more. A bare word is never read as a name
/// that begins with `is`, since `caused` means `causes`, the opposite of
/// `is caused by`; only `blocked` is.
fn nearest<'a>(typed: &str, names: &[&'a str]) -> Option<&'a str> {
    let plain = |name: &str| name.to_lowercase().replace(['_', '-'], " ");
    let typed = plain(typed).replace("related", "relates");
    let bare = !typed.contains(' ') && typed != "blocked";
    let begins = |name: &str| match name.strip_prefix("is ") {
        Some(rest) => name.starts_with(&typed) || (!bare && rest.starts_with(&typed)),
        None => name.starts_with(typed.strip_prefix("is ").unwrap_or(&typed)),
    };
    let mut near = names.iter().filter(|name| begins(&plain(name)));
    match (near.next(), near.next()) {
        (Some(name), None) if !typed.is_empty() => Some(name),
        _ => None,
    }
}

/// Refuses `name`, which no Link type has, with the line typed as its fix when
/// one Link name is close.
fn unknown_name(scheme: &Scheme, (from, name, to): (&str, &str, &str), present: bool) -> CliError {
    let names = scheme.link_names();
    let message = format!(
        "{name:?} is not a Link name; valid: {}; the Workspace's Scheme file defines more \
         under [link_types]",
        names.join(", ")
    );
    let refused = CliError::new("invalid_value", message)
        .with("field", "link")
        .with("allowed", names.clone());
    let verb = if present { "link" } else { "unlink" };
    match nearest(name, &names) {
        Some(meant) => {
            let [from, meant, to] = [from, meant, to].map(quoted);
            refused.fix(format!("tm {verb} {from} {meant} {to}"))
        }
        None => refused,
    }
}

pub(crate) fn run(words: &[String], present: bool) -> Result<Output, CliError> {
    here::write(|here| write(here, words, present))
}

fn write(
    here: &mut Here,
    words: &[String],
    present: bool,
) -> Result<(Output, Vec<String>), CliError> {
    let (from, name, to) = match words {
        [from, name @ .., to] if !name.is_empty() => (from, name.join(" "), to),
        _ => {
            return Err(CliError::new(
                "usage",
                "expected an Issue, a Link name and an Issue, such as TM-2 is blocked by TM-1",
            ));
        }
    };
    // Link types are the Workspace's, so the directory's Scheme holds them all.
    let scheme = here.store.schemes().here().clone();
    let (typed_from, typed_to) = (from, to);
    let (from, to) = (here.issue(from)?, here.issue(to)?);
    // A held Link of a type the Scheme lacks is removed by its stored id,
    // which has no inward name, so it reads from its source alone.
    let held = if !present && is_id(&name) && scheme.link_type(&name).is_none() {
        (here.store.links(from)?.into_iter())
            .filter(|link| link.link_type == name && link.other == to)
            .map(|link| link.direction)
            .min_by_key(|direction| *direction == Direction::Inward)
    } else {
        None
    };
    let (link_type, name, reversed) = match (held, scheme.link_by_name(&name)) {
        (Some(Direction::Inward), _) => {
            return Err(CliError::new(
                "not_linked",
                format!(
                    "the Scheme no longer defines {name}, so its Link reads from its source: \
                     tm unlink {typed_to} {name} {typed_from}"
                ),
            )
            .with("type", name.as_str()));
        }
        (Some(_), _) => (name.clone(), name, false),
        (None, Some((known, reversed))) => {
            let shown = if reversed {
                known.inward
            } else {
                known.outward
            };
            (known.id.to_owned(), shown.to_owned(), reversed)
        }
        (None, None) => {
            return Err(unknown_name(
                &scheme,
                (typed_from, &name, typed_to),
                present,
            ));
        }
    };
    let (source, target) = if reversed { (to, from) } else { (from, to) };
    let identity = here.writer()?;

    let op = if present {
        here.store
            .link(&identity.actor, &link_type, source, target)?
    } else {
        match here
            .store
            .unlink_held(&identity.actor, &link_type, source, target)
        {
            Err(StoreError::NotLinked { .. }) => {
                return Err(not_linked(here, &link_type, &name, from, to)?);
            }
            other => other?,
        }
    };

    let keys = here.store.issues(&[from, to])?;
    let key = |id: Uuid| {
        keys.iter()
            .find(|view| view.id == id)
            .and_then(|view| view.key.clone())
    };
    let shown = |id: Uuid| tm_store::shown_key(key(id).as_deref(), id);
    let text = format!(
        "{} {}{name} {}\n",
        shown(from),
        if present { "" } else { "no longer " },
        shown(to)
    );
    let data = json!({
        "link": {
            "type": link_type,
            "name": name,
            "from": { "id": from, "key": key(from) },
            "to": { "id": to, "key": key(to) },
            "present": present,
        },
    });
    let output = here.undoable(Output::new(text, data), op.op_id, &identity.actor)?;
    Ok((output, identity.warnings))
}

/// `not_linked`, naming the Links the pair does hold.
fn not_linked(
    here: &Here,
    link_type: &str,
    name: &str,
    from: Uuid,
    to: Uuid,
) -> Result<CliError, CliError> {
    let held: Vec<String> = here
        .store
        .links(from)?
        .into_iter()
        .filter(|held| held.other == to)
        .map(|held| held.name)
        .collect();
    Ok(CliError::new(
        "not_linked",
        if held.is_empty() {
            format!("the two Issues hold no {name} Link, and no other Link")
        } else {
            format!(
                "the two Issues hold no {name} Link; from the first they read: {}",
                held.join(", ")
            )
        },
    )
    .with("type", link_type)
    .with("held", held))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_link_name_nearly_typed_is_the_one_it_begins_as() {
        let scheme = tm_core::Scheme::built_in();
        let names = scheme.link_names();
        for (typed, meant) in [
            ("relate", Some("relates to")),
            ("relates", Some("relates to")),
            ("related", Some("relates to")),
            ("is related to", Some("relates to")),
            ("block", Some("blocks")),
            ("cause", Some("causes")),
            ("blocked", Some("is blocked by")),
            ("is blocked", Some("is blocked by")),
            ("Blocked-By", Some("is blocked by")),
            ("caused by", Some("is caused by")),
            ("is superseded", Some("is superseded by")),
            ("derived from", Some("is derived from")),
            ("caused", None),
            ("superseded", None),
            ("duplicated", None),
            ("derived", None),
            ("blocker", None),
            ("blocker of", None),
            ("duplicate of", None),
            ("depends on", None),
            ("is", None),
            ("", None),
        ] {
            assert_eq!(nearest(typed, &names), meant, "{typed}");
        }
    }
}
