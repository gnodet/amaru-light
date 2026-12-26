//! Taking what the daemon file still declares into the database.
//!
//! This is for the one release in which the file may still declare runtimes,
//! projects and policy keys (see `crate::settings::Declared`). Each is stored
//! once. Until then the file was in force, and a copy stored from the web page
//! was ignored: the first time, the file replaces that copy. After that the
//! database wins: an entry the file declares differently is reported, and one
//! deleted on the web page does not come back.

use super::transfer::{RuntimeEntry, same_project};
use crate::{
    db::{Adopted, Store},
    scheduler::log,
    settings::{Declared, Policy, ProjectSettings, SelfReview, Settings},
};
use anyhow::Result;
use std::path::Path;

/// What became of one declared entry.
enum Outcome {
    Stored,
    /// The database had another copy, which was not in force.
    Replaced,
    /// The database has the same, or had it and it was deleted since.
    Kept,
    Differs,
}

/// What became of each declared entry, by its name in `Declared::names`.
type Said = Vec<(String, Result<Outcome>)>;

/// Store what `file` declares and the database did not take yet. What it
/// replaces, has differently or cannot take is added to the problems the page
/// shows; what it cannot take is no longer among the declared entries, which a
/// person is told to remove from the file.
pub fn adopt(store: &Store, file: &mut Settings) -> Result<()> {
    if file.declared.is_empty() {
        return Ok(());
    }
    let said = store.together(|| adopt_all(store, &file.declared, &file.base_dir))?;
    for (what, outcome) in &said {
        let problem = match outcome {
            Ok(Outcome::Stored) => {
                log(&format!("settings: {what} moved into the database"));
                continue;
            }
            Ok(Outcome::Kept) => continue,
            Ok(Outcome::Replaced) => "the daemon file's settings, which were in force, \
                replaced another copy stored from the web page"
                .to_owned(),
            Ok(Outcome::Differs) => {
                "the daemon file declares it differently; the stored settings are used".to_owned()
            }
            Err(e) => format!("not taken from the daemon file, so keep it there: {e:#}"),
        };
        file.sources.problems.push(format!("{what}: {problem}"));
    }
    renames(store, file)?;
    let failed = |name: &String| said.iter().any(|(what, o)| what == name && o.is_err());
    file.sources.declared.retain(|name| !failed(name));
    Ok(())
}

/// Report each declared runtime that is stored under a name the web page
/// does not take for a new one: an export of it is refused on another host.
fn renames(store: &Store, file: &mut Settings) -> Result<()> {
    let stored = store.runtimes()?;
    for name in file.declared.runtimes.keys() {
        if stored.contains_key(name) && super::valid_runtime_name(name).is_err() {
            file.sources.problems.push(format!(
                "agents.{name}: the web page does not take this name for a new runtime \
                 (lowercase letters, digits, - and _, starting with a letter), and another \
                 host refuses an export of it: rename the runtime on the web page"
            ));
        }
    }
    Ok(())
}

/// Take each entry on its own: one that cannot be taken leaves the others.
/// `dir` is the daemon file's.
fn adopt_all(store: &Store, declared: &Declared, dir: &Path) -> Result<Said> {
    let before = store.adopted()?;
    let mut seen = before.clone();
    let mut said = Said::new();
    for (name, runtime) in &declared.runtimes {
        let known = before.runtimes.contains(name);
        let outcome = store.together(|| {
            let entry = RuntimeEntry::from_file(runtime, dir)?;
            adopt_runtime(store, name, &entry, known)
        });
        if outcome.is_ok() {
            seen.runtimes.insert(name.clone());
        }
        said.push((format!("agents.{name}"), outcome));
    }
    for project in &declared.projects {
        let repo = project.repo.to_lowercase();
        let known = before.projects.contains(&repo);
        let outcome = store.together(|| adopt_project(store, project, known));
        if outcome.is_ok() {
            seen.projects.insert(repo);
        }
        said.push((format!("project {}", project.repo), outcome));
    }
    adopt_policy(store, declared, &mut seen, &mut said)?;
    if seen != before {
        store.save_adopted(&seen)?;
    }
    Ok(said)
}

/// What to say of a file that still declares entries, for one release.
pub fn deprecation(file: &Settings) -> Option<String> {
    let declared = &file.sources.declared;
    let path = file.sources.file.as_ref()?;
    (!declared.is_empty()).then(|| {
        format!(
            "{} still declares {}. The database holds them now: remove them from the file. \
             The next release refuses them; `amaru config apply` takes such settings from a file.",
            path.display(),
            declared.join(", ")
        )
    })
}

fn adopt_runtime(store: &Store, name: &str, entry: &RuntimeEntry, known: bool) -> Result<Outcome> {
    let stored = store.runtimes()?.remove(name);
    match &stored {
        Some(stored) if entry.is(store, stored)? => return Ok(Outcome::Kept),
        Some(_) if known => return Ok(Outcome::Differs),
        None if known => return Ok(Outcome::Kept),
        _ => {}
    }
    entry.save(store, name, None)?;
    Ok(taken_over(stored.is_some()))
}

/// The outcome of an entry that is stored now, by whether another copy was.
const fn taken_over(had: bool) -> Outcome {
    if had {
        Outcome::Replaced
    } else {
        Outcome::Stored
    }
}

fn adopt_project(store: &Store, project: &ProjectSettings, known: bool) -> Result<Outcome> {
    let stored = store.project(&project.repo)?;
    if known {
        return Ok(match stored {
            Some(stored) if !same_project(store, project, &stored)? => Outcome::Differs,
            _ => Outcome::Kept,
        });
    }
    // Saved also over a copy that names a changed profile of the same runtime:
    // the file meant the runtime as it is.
    let project = without_unused_reviewer(store, project)?;
    project.check_runtimes(&store.runtimes()?)?;
    let saved = store.save_project(&project)?;
    let Some(mut before) = stored else {
        return Ok(Outcome::Stored);
    };
    before.repo.clone_from(&saved.repo);
    let same = serde_json::to_value(&before)? == serde_json::to_value(&saved)?;
    Ok(if same {
        Outcome::Kept
    } else {
        Outcome::Replaced
    })
}

/// A file could name a reviewer that is gone as long as the project did not
/// review with it.
pub(super) fn without_unused_reviewer(
    store: &Store,
    project: &ProjectSettings,
) -> Result<ProjectSettings> {
    let mut project = project.clone();
    if project.review.self_review != SelfReview::OtherAgent
        && let Some(key) = project.review.reviewer_agent.as_deref()
        && store.runtime_of(key)?.is_none()
    {
        project.review.reviewer_agent = None;
    }
    Ok(project)
}

fn adopt_policy(
    store: &Store,
    declared: &Declared,
    seen: &mut Adopted,
    said: &mut Said,
) -> Result<()> {
    let before = store.policy()?;
    let mut stored = before.clone();
    for (key, path) in Policy::KEYS {
        let Some(value) = declared.policy.get(key)? else {
            continue;
        };
        let outcome = match stored.get(key)? {
            Some(same) if same == value => Outcome::Kept,
            Some(_) if seen.policy.contains(key) => Outcome::Differs,
            None if seen.policy.contains(key) => Outcome::Kept,
            had => {
                stored.set(key, value)?;
                taken_over(had.is_some())
            }
        };
        said.push((path.to_owned(), Ok(outcome)));
        seen.policy.insert(key.to_owned());
    }
    if stored != before {
        store.save_policy(&stored)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests;
