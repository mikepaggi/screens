//! Giving a token a value of its own in one mode, such as dark.

use super::{EditError, token_group, token_value_for};
use crate::model::token_ref;
use crate::modes::tidy;
use crate::project::Project;
use serde_json::{Map, Value as Json};
use std::path::{Path, PathBuf};

fn invalid(field: &str, reason: String) -> EditError {
    EditError::Invalid {
        field: field.into(),
        reason,
    }
}

fn read(file: &Path) -> Result<Json, EditError> {
    let bad = |e: String| invalid("token", format!("{}: {e}", file.display()));
    let text = std::fs::read_to_string(file).map_err(|e| bad(e.to_string()))?;
    serde_json::from_str(&text).map_err(|e| bad(e.to_string()))
}

/// The files that a `$ref` in the resolver names, wherever it is in `json`.
fn files_in(json: &Json, dir: &Path, out: &mut Vec<PathBuf>) {
    match json {
        Json::Object(all) => {
            if let Some(file) = all.get("$ref").and_then(Json::as_str)
                && !file.contains('#')
            {
                out.push(tidy(&dir.join(file)));
            }
            all.values().for_each(|v| files_in(v, dir, out));
        }
        Json::Array(all) => all.iter().for_each(|v| files_in(v, dir, out)),
        _ => {}
    }
}

/// The file that a token's value in a mode is in or goes into: of the mode's
/// own files, the one that has it, else the one sharing the longest group with
/// it. Never one that is used for something else too, as that would change with
/// it, and never one outside the project or in its library. Absolute.
pub fn token_mode_file(
    project: &Project,
    path: &str,
    collection: &str,
    mode: &str,
) -> Result<PathBuf, EditError> {
    // Unlike what a screen can be set to, one picked by width will do.
    let known = project.modes.collection(collection);
    if !known.is_some_and(|c| c.modes.iter().any(|m| m == mode)) {
        let (_, reason) = project
            .modes
            .problem(collection, mode)
            .filter(|(code, _)| *code != "bad-value")
            .unwrap_or_else(|| ("", format!("`{collection}` has no mode `{mode}`")));
        return Err(invalid("mode", reason));
    }
    let resolver = project.modes.file.as_ref();
    let resolver = resolver.expect("a collection comes from a resolver");
    let resolver = tidy(&project.root.join(resolver));
    let doc = read(&resolver)?;
    let dir = resolver.parent().unwrap_or(Path::new(""));
    let mut every = Vec::new();
    files_in(&doc, dir, &mut every);
    let mut own = Vec::new();
    files_in(
        &doc["modifiers"][collection]["contexts"][mode],
        dir,
        &mut own,
    );
    own.retain(|f| project.is_own(f) && every.iter().filter(|e| *e == f).count() == 1);

    if let Some(token) = project.modes.value_in(path, collection, mode) {
        let file = tidy(&token.file);
        if own.contains(&file) {
            return Ok(file);
        }
        return Err(invalid(
            "token",
            format!(
                "the value of `{path}` in `{mode}` is in {}, which can't be edited here: it is read-only, used for something else too, or the resolver file itself",
                file.strip_prefix(tidy(&project.root))
                    .unwrap_or(&file)
                    .display()
            ),
        ));
    }
    let shared = |file: &PathBuf| {
        let Ok(doc) = read(file) else { return 0 };
        let mut at = Some(&doc);
        let groups = path.split('.').take_while(|part| {
            at = at.and_then(|v| v.get(part));
            at.is_some()
        });
        groups.count()
    };
    // Of those that are equal, the last wins, as it does when they are read.
    own.into_iter().max_by_key(shared).ok_or_else(|| {
        let is_default = known.is_some_and(|c| c.default == mode);
        invalid(
            "mode",
            if is_default {
                format!("`{mode}` is the default of `{collection}` and has no token file of its own: it shows the token's ordinary value")
            } else {
                format!("`{mode}` has no token file of the project's own; add one to its `contexts` in the resolver file first")
            },
        )
    })
}

/// A value as someone writes it, as DTCG has it for a type.
fn dtcg(value: &Json, kind: Option<&str>) -> Result<Json, EditError> {
    let field = match (kind, value) {
        (_, Json::String(s)) if token_ref(s).is_some() => return Ok(value.clone()),
        (Some("color"), Json::String(_)) => "fill",
        (Some("dimension"), Json::Number(_)) => "width",
        (Some("color" | "dimension"), v) if !v.is_object() => {
            let wanted = match kind {
                Some("color") => "a CSS color",
                _ => "a number of points",
            };
            return Err(invalid(
                "value",
                format!("`{v}` must be {wanted} or a `{{token}}`"),
            ));
        }
        _ => return Ok(value.clone()),
    };
    match token_value_for(field, value) {
        Ok((_, value)) => Ok(value),
        Err(EditError::Invalid { reason, .. }) => Err(invalid("value", reason)),
        Err(e) => Err(e),
    }
}

/// Takes a token out, and the groups that are left with nothing in them.
fn remove(group: &mut Map<String, Json>, parts: &[&str]) {
    let Some((first, rest)) = parts.split_first() else {
        return;
    };
    if rest.is_empty() {
        group.remove(*first);
    } else if let Some(Json::Object(inner)) = group.get_mut(*first) {
        remove(inner, rest);
        if inner.keys().all(|k| k == "$type") {
            group.remove(*first);
        }
    }
}

/// Gives a token a value of its own in one mode of a collection, or with null
/// takes it away, so that the mode shows the ordinary value again. A color can
/// be CSS and a dimension a number. Returns the token file written.
pub fn set_token_mode(
    project: &mut Project,
    path: &str,
    collection: &str,
    mode: &str,
    value: &Json,
) -> Result<PathBuf, EditError> {
    let file = token_mode_file(project, path, collection, mode)?;
    let here = [(collection.to_owned(), mode.to_owned())];
    let kind = match project.tokens.get(path) {
        Some(_) => project.tokens.kind_of(path).ok().flatten(),
        None => {
            let tokens = project.tokens_in(&here.into_iter().collect());
            if tokens.get(path).is_none() {
                return Err(invalid(
                    "token",
                    format!(
                        "there is no token `{path}`; make it first, such as with a raw value that is promoted to a token"
                    ),
                ));
            }
            tokens.kind_of(path).ok().flatten()
        }
    };
    let mut doc = read(&file)?;
    let parts: Vec<&str> = path.split('.').collect();
    let mut wanted = None;
    if value.is_null() {
        if project.modes.value_in(path, collection, mode).is_none() {
            return Err(invalid(
                "token",
                format!("`{path}` has no value of its own in `{mode}`"),
            ));
        }
        remove(doc.as_object_mut().expect("it was read as tokens"), &parts);
    } else {
        let value = dtcg(value, kind.as_deref())?;
        let (last, groups) = parts.split_last().expect("split never yields nothing");
        let (group, inherited) = token_group(&mut doc, groups, path, &file)?;
        let entry = group
            .entry(last.to_string())
            .or_insert_with(|| Json::Object(Map::new()));
        let token = entry
            .as_object_mut()
            .ok_or_else(|| invalid("token", format!("`{path}` is not a token")))?;
        if let Some(kind) = kind
            && !token.contains_key("$type")
            && inherited.as_ref() != Some(&kind)
        {
            token.insert("$type".into(), Json::from(kind));
        }
        token.insert("$value".into(), value.clone());
        wanted = Some(value);
    }
    project.save_token_file(&file, &doc)?;
    *project = Project::open(&project.root)?;
    let now = project.modes.value_in(path, collection, mode);
    if now.map(|t| &t.value) != wanted.as_ref() {
        return Err(invalid(
            "token",
            format!("another file of `{mode}` sets `{path}` too, and wins; change it there"),
        ));
    }
    Ok(file)
}
