//! Field changes as the writing commands build them from their flags.

use std::collections::BTreeSet;
use std::io::{self, IsTerminal as _, Read as _};

use serde_json::{Value, json};
use tm_core::Change;
use tm_core::scheme::{FieldType, Scheme, WAITING_ON};
use tm_core::violation::Held;
use tm_store::{IssueView, Store, StoreError};
use uuid::Uuid;

use crate::error::CliError;
use crate::here::Here;

/// Refuses the fields only their own commands write: Short-list membership,
/// whose ranks only `tm shortlist` chooses, who an Issue waits on, which
/// comes with its question, and its snooze.
pub(crate) fn not_owned(field: &str) -> Result<(), String> {
    match field {
        "shortlist" | "shortlist_rank" => {
            Err("put an Issue on a Short-list with tm shortlist add, move or remove".into())
        }
        WAITING_ON => Err("tm ask and tm answer change who an Issue waits on".into()),
        tm_core::snooze::FIELD => Err("snooze an Issue with tm defer".into()),
        _ => Ok(()),
    }
}

/// `FIELD=VALUE`, split at the first `=`.
pub(crate) fn split_pair(pair: &str) -> Result<(String, String), String> {
    let (field, value) = pair
        .split_once('=')
        .ok_or_else(|| format!("expected FIELD=VALUE, such as priority=high, not {pair:?}"))?;
    not_placeholder(value)?;
    Ok((field.to_owned(), value.to_owned()))
}

/// Refuses a value written as one word in angle brackets, such as `<value>`,
/// as tm's fixes and help name what a person replaces, so a fix pasted
/// unchanged stores nothing. Markup such as `<b>x</b>` is text.
pub(crate) fn not_placeholder(value: &str) -> Result<(), String> {
    let value = value.trim();
    let word = value
        .strip_prefix('<')
        .and_then(|rest| rest.strip_suffix('>'));
    if word.is_some_and(|word| {
        !word.is_empty() && !word.contains(|c: char| c == '<' || c == '>' || c.is_whitespace())
    }) {
        return Err(format!(
            "{value} is a placeholder; replace it with a real value"
        ));
    }
    Ok(())
}

/// A warning for each title or description `changes` set that holds an HTML
/// entity, as text an Agent escaped by mistake does; it is stored as written.
pub(crate) fn entity_warnings(changes: &[Change]) -> Vec<String> {
    changes
        .iter()
        .filter_map(|change| match change {
            Change::SetField { field, value, .. } if field == "title" || field == "description" => {
                let entity = tm_core::entities::found(value.as_str()?)?;
                Some(format!(
                    "the {field} holds {entity}, as escaped HTML does; it is stored as written, \
                     so write the character itself if that is what you meant"
                ))
            }
            _ => None,
        })
        .collect()
}

/// A clap value parser for text that must not be a placeholder.
pub(crate) fn text_value(value: &str) -> Result<String, String> {
    not_placeholder(value).map(|()| value.to_owned())
}

pub(crate) fn set(field: &str, value: Value) -> Change {
    Change::SetField {
        field: field.to_owned(),
        label: String::new(),
        value,
        value_label: None,
    }
}

/// A `--set` value as the field's type stores it: a number or boolean where
/// the Scheme says so, else the text. Text that does not parse is passed on
/// for the store to refuse with the field's rules.
pub(crate) fn typed(scheme: &Scheme, field: &str, value: &str) -> Value {
    match scheme.field(field).map(|field| &field.field_type) {
        Some(FieldType::Number) => value
            .parse::<f64>()
            .ok()
            .and_then(serde_json::Number::from_f64)
            .map_or_else(|| json!(value), Value::Number),
        Some(FieldType::Boolean) => value
            .parse::<bool>()
            .map_or_else(|_| json!(value), Value::Bool),
        _ => json!(value),
    }
}

/// `set` with each value given to an Issue reference field, by Key or id, as
/// the id the field stores; a `-` still to be read is left. A blank one is
/// refused, pointing `tm edit` of the Issue `edited` names at `--unset`.
pub(crate) fn resolved(
    here: &Here,
    scheme: &Scheme,
    set: &[(String, String)],
    edited: Option<&str>,
) -> Result<Vec<(String, String)>, CliError> {
    let mut set = set.to_vec();
    for (field, value) in &mut set {
        if value != "-" && scheme.is_reference(field) {
            if value.trim().is_empty() {
                return Err(blank_reference(field, edited));
            }
            *value = here.issue(value.trim())?.to_string();
        }
    }
    Ok(set)
}

fn blank_reference(field: &str, edited: Option<&str>) -> CliError {
    let err = |advice: &str| {
        CliError::new("invalid_value", format!("{field} is blank; {advice}")).with("field", field)
    };
    match edited {
        Some(issue) => err(&format!("clear it with --unset {field}"))
            .fix(format!("tm edit {issue} --unset {field}")),
        None => err("leave the field out"),
    }
}

/// [`read_stdin`] then [`resolved`]. Inline values are looked up before
/// stdin is read, so a mistake keeps the piped text.
pub(crate) fn read_resolved(
    here: &Here,
    scheme: &Scheme,
    set: &[(String, String)],
    (blank, edited): (&str, Option<&str>),
) -> Result<Vec<(String, String)>, CliError> {
    let set = resolved(here, scheme, set, edited)?;
    resolved(here, scheme, &read_stdin(&set, blank)?, edited)
}

/// The Issue `id` names, by id and, where it has one, Key, marked `missing`
/// when it names no Issue held here, such as text kept from before a field
/// became a reference. Every JSON view of an Issue reference takes this shape.
pub(crate) fn referred(store: &Store, id: &str) -> Result<Value, CliError> {
    // Only the spelling a write stores, so a filter by the same Issue finds it.
    let found = match Uuid::parse_str(id) {
        Ok(uuid) if uuid.to_string() == id => store.issue(uuid)?,
        _ => None,
    };
    Ok(match found {
        Some(view) => json!({ "id": id, "key": view.key }),
        None => json!({ "id": id, "key": null, "missing": true }),
    })
}

/// A [`referred`] value as text: its Key, else its id, saying when it names
/// no Issue.
pub(crate) fn referred_text(referred: &Value) -> String {
    let id = referred["id"].as_str().unwrap_or_default();
    match referred["key"].as_str() {
        Some(key) => key.to_owned(),
        None if referred["missing"] == true => format!("{id} (names no Issue)"),
        None => id.to_owned(),
    }
}

/// A value of `field` as a change line shows it: an Issue reference as
/// [`referred`] gives it, anything else as it is.
pub(crate) fn shown_value(
    store: &Store,
    scheme: &Scheme,
    field: &str,
    value: Value,
) -> Result<Value, CliError> {
    match value {
        Value::String(id) if scheme.is_reference(field) => referred(store, &id),
        other => Ok(other),
    }
}

/// A label to add, or with `present` false, to remove.
pub(crate) fn label(elem: &str, present: bool) -> Change {
    element("labels", elem, present)
}

/// `--add` or `--remove FIELD=VALUE`: labels keep their own flags.
pub(crate) fn element_value(pair: &str) -> Result<(String, String), String> {
    let (field, value) = split_pair(pair)?;
    if field == "labels" {
        return Err("change labels with --label and --remove-label".into());
    }
    not_owned(&field).map(|()| (field, value))
}

/// Refuses an element for a field the Scheme lacks or that holds one value,
/// and an option a multi select lacks. A value the Issue holds can always be
/// removed, as the store allows, however the Scheme changed since; any other
/// is checked, so a mistyped `--remove` is no silent no-op.
pub(crate) fn several(
    scheme: &Scheme,
    adds: &[(String, String)],
    removes: &[(String, String)],
    held: impl Fn(&str, &str) -> bool,
) -> Result<(), CliError> {
    let pairs = adds.iter().map(|pair| (pair, false));
    for ((name, elem), removing) in pairs.chain(removes.iter().map(|pair| (pair, true))) {
        if removing && held(name, elem) {
            continue;
        }
        let def = tm_store::settable(scheme, name)?;
        if !def.field_type.is_multi() {
            return Err(CliError::new(
                "invalid_value",
                format!("{name} holds one value; give it with --set"),
            )
            .with("field", name.as_str()));
        }
        if def.field_type == FieldType::MultiSelect && def.option(elem).is_none() {
            return Err(StoreError::Invalid {
                field: name.clone(),
                reason: "has no such option".into(),
                valid: def.options.iter().map(|choice| choice.id.clone()).collect(),
            }
            .into());
        }
    }
    Ok(())
}

/// An element of `field` to add, or with `present` false, to remove.
pub(crate) fn element(field: &str, elem: &str, present: bool) -> Change {
    let field = field.to_owned();
    let elem = elem.to_owned();
    if present {
        Change::Add {
            field,
            label: String::new(),
            elem,
            elem_label: None,
        }
    } else {
        Change::Remove {
            field,
            label: String::new(),
            elem,
            elem_label: None,
        }
    }
}

/// Refuses a field named twice, since the later value would silently win.
pub(crate) fn given_once<'a>(fields: impl IntoIterator<Item = &'a String>) -> Result<(), CliError> {
    let mut seen = BTreeSet::new();
    for field in fields {
        if !seen.insert(field) {
            return Err(
                CliError::new("invalid_value", format!("{field} is given more than once"))
                    .with("field", field.as_str()),
            );
        }
    }
    Ok(())
}

/// Refuses a field the Scheme does not define or computes itself, as the
/// store would, but before stdin is read, so a mistyped field keeps the
/// piped text.
pub(crate) fn known<'a>(
    scheme: &Scheme,
    names: impl IntoIterator<Item = &'a String>,
) -> Result<(), CliError> {
    for name in names {
        tm_store::settable(scheme, name)?;
    }
    Ok(())
}

/// Refuses a label to add that the store would refuse whatever else is
/// written: blank, or holding a control character.
pub(crate) fn labels<'a>(labels: impl IntoIterator<Item = &'a String>) -> Result<(), CliError> {
    for label in labels {
        // Trimmed first, as the store does, so a trailing newline is no
        // control character.
        let written = label.trim();
        let reason = if written.is_empty() {
            "cannot hold an empty label"
        } else if written.chars().any(char::is_control) {
            "cannot hold control characters"
        } else if not_placeholder(written).is_err() {
            "cannot hold a placeholder such as <label>; replace it with a real label"
        } else {
            continue;
        };
        return Err(StoreError::Invalid {
            field: "labels".into(),
            reason: reason.into(),
            valid: Vec::new(),
        }
        .into());
    }
    Ok(())
}

/// The fields a write of `set` and `unset` to `view` may change, judged
/// before stdin is read: a piped value may change its field, an inline one
/// only when it differs, and an unset only a field that holds a value.
pub(crate) fn written<'a>(
    scheme: &Scheme,
    view: &IssueView,
    set: &'a [(String, String)],
    unset: &'a [String],
) -> Vec<&'a str> {
    let set = set.iter().filter(|(field, value)| {
        value == "-"
            || !view
                .fields
                .get(field)
                .is_some_and(|before| crate::edit::same(before, &typed(scheme, field, value)))
    });
    let unset = unset.iter().filter(|field| {
        view.fields
            .get(*field)
            .is_some_and(|value| !value.is_null())
    });
    set.map(|(field, _)| field.as_str())
        .chain(unset.map(String::as_str))
        .collect()
}

/// The `--set` fields whose value is read from stdin.
pub(crate) fn piped(set: &[(String, String)]) -> Vec<&str> {
    set.iter()
        .filter(|(_, value)| value == "-")
        .map(|(field, _)| field.as_str())
        .collect()
}

/// `--set` values with a `-` read from stdin. Stdin is read once, never from
/// a terminal, and a blank value is refused with `blank`'s advice.
pub(crate) fn read_stdin(
    set: &[(String, String)],
    blank: &str,
) -> Result<Vec<(String, String)>, CliError> {
    let from_stdin = piped(set);
    if from_stdin.len() > 1 {
        return Err(CliError::new(
            "invalid_value",
            format!(
                "only one field can read stdin, not {}",
                from_stdin.join(", ")
            ),
        ));
    }
    let read = match from_stdin.first() {
        Some(field) => Some(stdin(field, blank)?),
        None => None,
    };
    Ok(set
        .iter()
        .map(|(field, value)| match (value.as_str(), &read) {
            ("-", Some(read)) => (field.clone(), read.clone()),
            _ => (field.clone(), value.clone()),
        })
        .collect())
}

fn stdin(field: &str, blank: &str) -> Result<String, CliError> {
    let read = read_stdin_text(field)?;
    let read = read.trim_end_matches(['\n', '\r']).to_owned();
    if read.trim().is_empty() {
        return Err(refused(field, &format!("is blank; {blank}")));
    }
    Ok(read)
}

/// All of stdin as `field`'s text, refused from a terminal, where reading
/// would wait on a prompt nobody sees.
pub(crate) fn read_stdin_text(field: &str) -> Result<String, CliError> {
    let mut stdin = io::stdin();
    if stdin.is_terminal() {
        return Err(refused(
            field,
            "is a terminal; pipe the value in, as with < FILE",
        ));
    }
    let mut read = String::new();
    match stdin.read_to_string(&mut read) {
        Ok(_) => Ok(read),
        Err(err) if err.kind() == io::ErrorKind::InvalidData => Err(refused(field, "is not UTF-8")),
        Err(err) => Err(CliError::new("io", format!("stdin: {err}")).with("path", "-")),
    }
}

pub(crate) fn refused(field: &str, reason: &str) -> CliError {
    CliError::new("invalid_value", format!("{field} from stdin {reason}"))
        .with("field", field)
        .with("reason", reason)
}

/// The fields a requirement refuses an Issue for, as a refusal names them.
/// One that holds only its type's Description template says so, since
/// `tm show` prints it, and its fix pipes the text in, as a template is
/// written.
pub(crate) struct Lacking<'a> {
    scheme: &'a Scheme,
    names: &'a [String],
    /// The description holds only its type's Description template.
    unfilled: bool,
}

impl<'a> Lacking<'a> {
    pub(crate) fn of(scheme: &'a Scheme, view: &IssueView, names: &'a [String]) -> Self {
        let unfilled = view.held(scheme, "description") == Held::Template;
        Self::with(scheme, names, unfilled)
    }

    /// For a refusal judged without the Issue at hand: `unfilled` says its
    /// description holds only the template.
    pub(crate) fn with(scheme: &'a Scheme, names: &'a [String], unfilled: bool) -> Self {
        Self {
            scheme,
            names,
            unfilled,
        }
    }

    fn is_unfilled(&self, name: &str) -> bool {
        self.unfilled && name == "description"
    }

    pub(crate) fn named(&self) -> String {
        (self.names.iter())
            .map(|name| {
                if self.is_unfilled(name) {
                    format!("{name} (still its type's Description template)")
                } else {
                    name.clone()
                }
            })
            .collect::<Vec<_>>()
            .join(", ")
    }

    /// [`described`], with `"unfilled": true` on a field holding the template.
    pub(crate) fn described(&self) -> Vec<Value> {
        let mut described = described(self.scheme, self.names);
        for (entry, name) in described.iter_mut().zip(self.names) {
            if self.is_unfilled(name) {
                entry["unfilled"] = json!(true);
            }
        }
        described
    }

    pub(crate) fn placeholders(&self) -> impl Iterator<Item = String> + '_ {
        (self.names.iter()).map(|name| {
            if self.is_unfilled(name) {
                format!("--set {}", quoted(&format!("{name}=-")))
            } else {
                placeholder(self.scheme, name)
            }
        })
    }
}

/// Each field as `missing_fields` names it, with the values the Scheme allows
/// where it lists them.
pub(crate) fn described(scheme: &Scheme, fields: &[String]) -> Vec<Value> {
    fields
        .iter()
        .map(|name| {
            let allowed: Vec<&str> = match scheme.field(name).map(|field| &field.field_type) {
                Some(FieldType::IssueType) => scheme
                    .types
                    .iter()
                    .map(|issue_type| issue_type.id.as_str())
                    .collect(),
                Some(FieldType::Priority) => scheme
                    .priorities
                    .iter()
                    .map(|level| level.id.as_str())
                    .filter(|level| *level != "none")
                    .collect(),
                Some(FieldType::SingleSelect | FieldType::MultiSelect) => {
                    scheme.field(name).map_or_default(|field| {
                        field
                            .options
                            .iter()
                            .map(|choice| choice.id.as_str())
                            .collect()
                    })
                }
                _ => Vec::new(),
            };
            if allowed.is_empty() {
                json!({ "name": name })
            } else {
                json!({ "name": name, "allowed": allowed })
            }
        })
        .collect()
}

/// The flag that gives `name` a value in a fix, the value a placeholder.
pub(crate) fn placeholder(scheme: &Scheme, name: &str) -> String {
    let (flag, value) = match name {
        "type" => ("--type", "<type>".to_owned()),
        "title" => ("--title", "<title>".to_owned()),
        "labels" => ("--label", "<label>".to_owned()),
        "parent" => ("--parent", "<key>".to_owned()),
        _ if is_multi(scheme, name) => ("--add", format!("{name}=<value>")),
        _ => ("--set", format!("{name}=<value>")),
    };
    format!("{flag} {}", quoted(&value))
}

/// Whether `tm move --set` can give `name` a value: one value, and not a
/// parent, which has its own flag.
pub(crate) fn moves_can_set(scheme: &Scheme, name: &str) -> bool {
    name != "parent" && !is_multi(scheme, name)
}

pub(crate) fn is_multi(scheme: &Scheme, name: &str) -> bool {
    name == "labels"
        || scheme
            .field(name)
            .is_some_and(|field| field.field_type.is_multi())
}

/// `value` as one POSIX shell word, for a fix to run as printed. A leading
/// `=` is quoted, since zsh expands `=cmd` to the command's path.
pub(crate) fn quoted(value: &str) -> String {
    let plain = !value.is_empty()
        && !value.starts_with('=')
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.,:/=@+%".contains(&b));
    if plain {
        value.to_owned()
    } else {
        format!("'{}'", value.replace('\'', r"'\''"))
    }
}

#[cfg(test)]
mod tests {
    use tm_core::scheme::Field;

    use super::*;

    #[test]
    fn a_word_any_shell_could_rewrite_is_quoted() {
        assert_eq!(quoted("src/a.rs"), "src/a.rs");
        assert_eq!(quoted("a=b"), "a=b");
        assert_eq!(quoted("=ls"), "'=ls'");
        assert_eq!(quoted("it's"), r"'it'\''s'");
        assert_eq!(quoted(""), "''");
    }

    #[test]
    fn a_set_value_takes_the_type_its_field_stores() {
        let mut scheme = Scheme::built_in();
        scheme.fields.push(Field {
            name: "points".into(),
            label: "Points".into(),
            field_type: FieldType::Number,
            builtin: false,
            derived: false,
            required: false,
            options: Vec::new(),
        });
        assert_eq!(typed(&scheme, "points", "3"), json!(3.0));
        assert_eq!(typed(&scheme, "points", "three"), json!("three"));
        assert_eq!(typed(&scheme, "archived", "true"), json!(true));
        assert_eq!(typed(&scheme, "title", "true"), json!("true"));
        assert_eq!(typed(&scheme, "nope", "1"), json!("1"));
    }
}
