//! `amaru config export` and `amaru config apply`: the runtimes, the projects,
//! the profiles they name and the policy, as one YAML document.
//!
//! An export holds no secret: the values of a runtime's environment variables
//! are left out (`null`), and accounts are named by id only. Applying creates
//! and changes what the document names, in one transaction, and deletes
//! nothing.

use super::{refused_accounts, valid_runtime_name, validate_project_agents};
use crate::{
    agents::{AgentKey, Profile, ProfileSpec, ResourceKind, ResourceSpec},
    db::{AgentScope, Store},
    lifecycle::Services,
    settings::{AgentSettings, Policy, ProjectSettings, ReasoningEffort, Settings, is_daemon_file},
};
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_yaml::{Mapping, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
    sync::Arc,
};

/// A runtime's instructions in a document: the text itself, so that one file
/// is enough.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct InstructionsEntry {
    /// The resource's id; without one, a resource with the same text is used.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    id: Option<String>,
    name: String,
    content: String,
}

/// A runtime as a document gives it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RuntimeEntry {
    /// Without the instructions and the withheld variables.
    settings: AgentSettings,
    instructions: Option<InstructionsEntry>,
    /// The variables whose value the document leaves out.
    withheld: BTreeSet<String>,
}

impl RuntimeEntry {
    /// A runtime of a daemon file, whose instructions are a file relative to
    /// `dir`.
    pub(super) fn from_file(runtime: &AgentSettings, dir: &Path) -> Result<Self> {
        let mut settings = runtime.clone();
        let instructions = settings.instructions.take();
        Ok(Self {
            settings,
            instructions: instructions
                .map(|file| read_instructions(dir, &file))
                .transpose()?,
            withheld: BTreeSet::new(),
        })
    }

    /// Read a runtime of a document. `instructions` may also be the path of a
    /// file, relative to `dir`.
    fn parse(value: Value, dir: &Path) -> Result<Self> {
        let Value::Mapping(mut map) = value else {
            bail!("a runtime is a mapping");
        };
        let env: BTreeMap<String, Option<String>> = taken(&mut map, "env")?.unwrap_or_default();
        let instructions = match map.remove("instructions") {
            None | Some(Value::Null) => None,
            Some(Value::String(file)) => Some(read_instructions(dir, &file)?),
            Some(entry) => Some(serde_yaml::from_value(entry).context("instructions")?),
        };
        let mut settings: AgentSettings = serde_yaml::from_value(map.into())?;
        let mut withheld = BTreeSet::new();
        for (name, value) in env {
            match value {
                Some(value) => drop(settings.env.insert(name, value)),
                None => drop(withheld.insert(name)),
            }
        }
        Ok(Self {
            settings,
            instructions,
            withheld,
        })
    }

    fn export(store: &Store, runtime: &AgentSettings) -> Result<Value> {
        let mut settings = runtime.clone();
        let env = std::mem::take(&mut settings.env);
        let id = settings.instructions.take();
        let mut value = serde_yaml::to_value(&settings)?;
        let map = value.as_mapping_mut().context("a runtime is a mapping")?;
        if !env.is_empty() {
            let names = env.into_keys().map(|name| (name.into(), Value::Null));
            map.insert("env".into(), names.collect::<Mapping>().into());
        }
        if let Some(id) = id {
            let r = store
                .resource(&id)?
                .with_context(|| format!("no resource {id}"))?;
            let entry = InstructionsEntry {
                id: Some(r.id),
                name: r.name,
                content: r.content,
            };
            map.insert("instructions".into(), serde_yaml::to_value(entry)?);
        }
        Ok(value)
    }

    /// Whether `stored` already is this runtime, whatever the document says
    /// it leaves out.
    pub(super) fn is(&self, store: &Store, stored: &AgentSettings) -> Result<bool> {
        let text = store.instructions(stored)?;
        let same_text = match (&self.instructions, &text) {
            (Some(entry), Some(text)) => entry.content.trim() == text.trim(),
            (None, None) => true,
            _ => false,
        };
        let mut wanted = self.settings.clone();
        wanted.instructions.clone_from(&stored.instructions);
        for name in &self.withheld {
            let Some(value) = stored.env.get(name) else {
                return Ok(false);
            };
            wanted.env.insert(name.clone(), value.clone());
        }
        Ok(same_text && wanted == *stored)
    }

    /// Store it as runtime `name`, over `stored`. Returns the variables whose
    /// value neither the document nor the database has.
    pub(super) fn save(
        &self,
        store: &Store,
        name: &str,
        stored: Option<&AgentSettings>,
    ) -> Result<Vec<String>> {
        let mut runtime = self.settings.clone();
        let mut missing = Vec::new();
        for variable in &self.withheld {
            match stored.and_then(|s| s.env.get(variable)) {
                Some(value) => drop(runtime.env.insert(variable.clone(), value.clone())),
                None => missing.push(variable.clone()),
            }
        }
        if let Some(entry) = &self.instructions {
            runtime.instructions = Some(entry.save(store)?);
        }
        store.save_runtime(name, &runtime)?;
        Ok(missing)
    }
}

impl InstructionsEntry {
    /// The id of the resource with this text, made or changed as needed.
    fn save(&self, store: &Store) -> Result<String> {
        let Some(id) = &self.id else {
            return store.instructions_resource(&self.name, &self.content);
        };
        let spec = ResourceSpec {
            kind: Some(ResourceKind::Instructions),
            name: self.name.clone(),
            content: self.content.clone(),
            ..ResourceSpec::default()
        }
        .clean()?;
        match store.resource(id)? {
            None => store.create_resource_as(id, &spec)?,
            Some(r) if r.kind != ResourceKind::Instructions => {
                bail!("resource {id} is no instructions")
            }
            Some(r) if r.content == spec.content && r.name == spec.name => {}
            Some(r) => {
                let spec = ResourceSpec {
                    description: r.description,
                    ..spec
                };
                store.update_resource(id, &spec)?;
            }
        }
        Ok(id.clone())
    }
}

/// `key` out of `map`, when it is there.
fn taken<T: serde::de::DeserializeOwned>(map: &mut Mapping, key: &str) -> Result<Option<T>> {
    match map.remove(key) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => serde_yaml::from_value(value)
            .map(Some)
            .with_context(|| key.to_owned()),
    }
}

fn read_instructions(dir: &Path, file: &str) -> Result<InstructionsEntry> {
    let path = dir.join(file);
    let content = std::fs::read_to_string(&path)
        .with_context(|| format!("cannot read the instructions {}", path.display()))?;
    let name = path.file_stem().map(|s| s.to_string_lossy().into_owned());
    Ok(InstructionsEntry {
        id: None,
        name: name.unwrap_or_else(|| file.to_owned()),
        content,
    })
}

/// A profile a project names, without its resources and MCP servers.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct ProfileEntry {
    name: String,
    role: String,
    runtime: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reasoning_effort: Option<ReasoningEffort>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    account: Option<String>,
}

impl ProfileEntry {
    fn of(p: &Profile) -> Self {
        Self {
            name: p.name.clone(),
            role: p.role.clone(),
            runtime: p.runtime.clone(),
            model: p.model.clone(),
            reasoning_effort: p.reasoning_effort,
            account: p.account.clone(),
        }
    }

    /// The profile to save over `stored`, which keeps what a document does not
    /// hold: its resources and MCP servers.
    fn spec(&self, stored: Option<&Profile>) -> Result<ProfileSpec> {
        ProfileSpec {
            name: self.name.clone(),
            role: self.role.clone(),
            runtime: self.runtime.clone(),
            model: self.model.clone(),
            reasoning_effort: self.reasoning_effort,
            account: self.account.clone(),
            resources: stored.map(|p| p.resources.clone()).unwrap_or_default(),
            mcp_servers: stored.map(|p| p.mcp_servers.clone()).unwrap_or_default(),
        }
        .clean()
    }

    /// Refuse a role, a runtime or an account that is not there.
    fn check(&self, store: &Store) -> Result<()> {
        if store.role(&self.role)?.is_none() {
            bail!("there is no role {}: create it first", self.role);
        }
        let runtime = store.runtimes()?.remove(&self.runtime);
        let runtime = runtime.with_context(|| format!("no runtime '{}'", self.runtime))?;
        let Some(account) = &self.account else {
            return Ok(());
        };
        let known = store.account(account)?.with_context(|| {
            format!(
                "there is no account {account}: create it first (its id comes from its name), \
                 or remove `account` to use the runtime's own sign-in"
            )
        })?;
        if known.driver != runtime.driver {
            bail!("account {account} does not sign in to {}", self.runtime);
        }
        Ok(())
    }
}

/// What an export holds, and an apply takes.
#[derive(Clone, Debug, Default)]
pub struct Document {
    runtimes: BTreeMap<String, RuntimeEntry>,
    /// By id.
    profiles: BTreeMap<String, ProfileEntry>,
    projects: Vec<ProjectSettings>,
    policy: Policy,
}

/// The document as YAML writes it.
#[derive(Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
struct Raw {
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    runtimes: BTreeMap<String, Value>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    profiles: BTreeMap<String, ProfileEntry>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    projects: Vec<ProjectSettings>,
    #[serde(skip_serializing_if = "Policy::is_empty")]
    policy: Policy,
}

impl Raw {
    /// Add a project, and the profiles it names.
    fn add(&mut self, store: &Store, project: ProjectSettings) -> Result<()> {
        let reviewer = project.review.reviewer_agent.as_deref();
        for key in project.agents().into_iter().chain(reviewer) {
            if let AgentKey::Profile(id) = AgentKey::parse(key)
                && let Some(p) = store.profile(id)?
            {
                self.profiles.insert(p.id.clone(), ProfileEntry::of(&p));
            }
        }
        self.projects.push(project);
        Ok(())
    }
}

impl Document {
    /// Read a file: an export, a project file (`repo:` at its top), or a
    /// daemon file of an earlier release.
    pub fn read(path: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("cannot read {}", path.display()))?;
        let dir = path.parent().unwrap_or(Path::new("."));
        let value: Value = serde_yaml::from_str(&text)
            .with_context(|| format!("invalid YAML in {}", path.display()))?;
        if is_daemon_file(&value) {
            return Self::declared(&Settings::load(path)?);
        }
        Self::parse(&text, &value, dir).with_context(|| format!("invalid {}", path.display()))
    }

    fn parse(text: &str, value: &Value, dir: &Path) -> Result<Self> {
        // From the text: the errors name a line.
        if value.get("repo").is_some() {
            return Ok(Self {
                projects: vec![serde_yaml::from_str(text)?],
                ..Self::default()
            });
        }
        let raw: Raw = serde_yaml::from_str::<Option<Raw>>(text)?.unwrap_or_default();
        let runtimes = raw.runtimes.into_iter().map(|(name, value)| {
            let entry =
                RuntimeEntry::parse(value, dir).with_context(|| format!("runtimes.{name}"))?;
            Ok((name, entry))
        });
        Ok(Self {
            runtimes: runtimes.collect::<Result<_>>()?,
            profiles: raw.profiles,
            projects: raw.projects,
            policy: raw.policy,
        })
    }

    /// What a daemon file of an earlier release declares.
    fn declared(file: &Settings) -> Result<Self> {
        let declared = &file.declared;
        let runtimes = declared.runtimes.iter().map(|(name, runtime)| {
            let entry = RuntimeEntry::from_file(runtime, &file.base_dir)?;
            Ok((name.clone(), entry))
        });
        Ok(Self {
            runtimes: runtimes.collect::<Result<_>>()?,
            profiles: BTreeMap::new(),
            projects: declared.projects.clone(),
            policy: declared.policy.clone(),
        })
    }
}

/// The document of what the database holds, as YAML.
pub fn export(store: &Store) -> Result<String> {
    let stored = store.stored()?;
    let runtimes = stored.runtimes.iter().map(|(name, runtime)| {
        let value = RuntimeEntry::export(store, runtime)
            .with_context(|| format!("cannot export runtime {name}"))?;
        Ok((name.clone(), value))
    });
    let mut raw = Raw {
        runtimes: runtimes.collect::<Result<_>>()?,
        policy: stored.policy,
        ..Raw::default()
    };
    for project in stored.projects {
        raw.add(store, project)?;
    }
    Ok(format!(
        "# From `amaru config export`; `amaru config apply` takes it.\n\
         # Secrets, accounts, the projects they are limited to and the values of `env`\n\
         # are not in it.\n{}",
        serde_yaml::to_string(&raw)?
    ))
}

/// Whether `project`, as a document gives it, is `stored`.
pub(super) fn same_project(
    store: &Store,
    project: &ProjectSettings,
    stored: &ProjectSettings,
) -> Result<bool> {
    let project = super::adopt::without_unused_reviewer(store, project)?;
    let mut project = over_stored(store, &project, Some(stored))?;
    project.repo.clone_from(&stored.repo);
    // As stored, so that what a file may write in two ways compares equal.
    Ok(serde_json::to_value(&project)? == serde_json::to_value(stored)?)
}

/// `project` with the stored profiles where it names only the runtime those
/// run on: the profile may have been changed since it was made for it.
pub(super) fn over_stored(
    store: &Store,
    project: &ProjectSettings,
    stored: Option<&ProjectSettings>,
) -> Result<ProjectSettings> {
    let mut project = project.clone();
    let Some(stored) = stored else {
        return Ok(project);
    };
    let runs_on = |key: &str, name: &str| -> Result<bool> {
        Ok(matches!(AgentKey::parse(key), AgentKey::Runtime(_))
            && store.runtime_of(name)?.as_deref() == Some(key))
    };
    if runs_on(&project.agent, &stored.agent)? {
        project.agent.clone_from(&stored.agent);
    }
    if let (Some(key), Some(name)) = (
        &mut project.review.reviewer_agent,
        &stored.review.reviewer_agent,
    ) && runs_on(key, name)?
    {
        key.clone_from(name);
    }
    Ok(project)
}

/// What an apply did, or would do.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Applied {
    /// A line per entry that is created or changed.
    pub changes: Vec<String>,
    /// What a person still has to do.
    pub warnings: Vec<String>,
}

/// Ends the transaction of a dry run without keeping it.
#[derive(Debug)]
struct DryRun;

impl std::fmt::Display for DryRun {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("dry run")
    }
}

impl std::error::Error for DryRun {}

/// Create and change what `documents` name, all or nothing. With `dry_run`
/// nothing is kept, but everything is checked. The caller has the daemon read
/// its settings again.
pub fn apply(svc: &Services, documents: &[Document], dry_run: bool) -> Result<Applied> {
    let mut out = Applied::default();
    let done = svc.store.together(|| {
        let before = svc.settings.compose(&svc.store.stored()?).sources.problems;
        for document in documents {
            apply_one(svc, document, &mut out)?;
        }
        check(svc, documents, &before, &mut out)?;
        if dry_run {
            bail!(DryRun);
        }
        Ok(())
    });
    match done {
        Err(e) if !e.is::<DryRun>() => Err(e),
        _ => Ok(out),
    }
}

fn apply_one(svc: &Services, document: &Document, out: &mut Applied) -> Result<()> {
    let store = &svc.store;
    for (name, entry) in &document.runtimes {
        apply_runtime(store, name, entry, out)?;
    }
    for (id, entry) in &document.profiles {
        apply_profile(store, id, entry, out).with_context(|| format!("profile {id}"))?;
    }
    for project in &document.projects {
        apply_project(store, project, out)?;
    }
    apply_policy(store, &document.policy, out)
}

fn apply_runtime(store: &Store, name: &str, entry: &RuntimeEntry, out: &mut Applied) -> Result<()> {
    let stored = store.runtimes()?.remove(name);
    if let Some(stored) = &stored
        && entry.is(store, stored)?
    {
        return Ok(());
    }
    // A runtime stored under a name the page does not take may still change.
    if stored.is_none() {
        valid_runtime_name(name)?;
    }
    let what = format!("runtime {name}");
    let missing = entry
        .save(store, name, stored.as_ref())
        .with_context(|| what.clone())?;
    let after = store.runtimes()?.remove(name);
    out.note(&what, stored.as_ref(), after.as_ref())?;
    if !missing.is_empty() {
        out.warnings.push(format!(
            "{what}: set the value of {} on the web page",
            missing.join(", ")
        ));
    }
    Ok(())
}

fn apply_project(store: &Store, project: &ProjectSettings, out: &mut Applied) -> Result<()> {
    let stored = store.project(&project.repo)?;
    if let Some(stored) = &stored
        && same_project(store, project, stored)?
    {
        return warn_of_choice(store, stored, out);
    }
    let project = super::adopt::without_unused_reviewer(store, project)?;
    let project = over_stored(store, &project, stored.as_ref())?;
    let what = format!("project {}", project.repo);
    let after = store.save_project(&project).with_context(|| what.clone())?;
    // As on the page: the agent chosen for the project wins over `agent`, so
    // keeping it would make the change do nothing.
    if stored.as_ref().is_some_and(|s| s.agent != after.agent) {
        store.choose_agent(&AgentScope::Project(after.repo.clone()), None)?;
    }
    out.note(&what, stored.as_ref(), Some(&after))?;
    warn_of_choice(store, &after, out)
}

/// Say so when new tickets of `project` get another agent than the document
/// names, because one was chosen for the project.
fn warn_of_choice(store: &Store, project: &ProjectSettings, out: &mut Applied) -> Result<()> {
    let repo = &project.repo;
    if let Some(chosen) = store.chosen_agent(&AgentScope::Project(repo.clone()))?
        && chosen != project.agent
    {
        out.warnings.push(format!(
            "project {repo}: new tickets get {chosen}, which was chosen for the project, \
             not {}; `amaru default-agent` changes that",
            project.agent
        ));
    }
    Ok(())
}

/// Set the keys `wanted` has; the others stay.
fn apply_policy(store: &Store, wanted: &Policy, out: &mut Applied) -> Result<()> {
    let mut policy = store.policy()?;
    let before = policy.clone();
    for (key, _) in Policy::KEYS {
        if let Some(value) = wanted.get(key)? {
            policy.set(key, value)?;
        }
    }
    if policy != before {
        policy.validate()?;
        store.save_policy(&policy)?;
        out.note("policy", Some(&before), Some(&policy))?;
    }
    Ok(())
}

fn apply_profile(store: &Store, id: &str, entry: &ProfileEntry, out: &mut Applied) -> Result<()> {
    entry.check(store)?;
    let stored = store.profile(id)?;
    let spec = entry.spec(stored.as_ref())?;
    let before = stored.as_ref().map(ProfileEntry::of);
    match &before {
        Some(same) if same == entry => return Ok(()),
        Some(_) => drop(store.update_profile(id, &spec)?),
        None => store.create_profile_as(id, &spec)?,
    }
    out.note(&format!("profile {id}"), before.as_ref(), Some(entry))
}

/// Refuse the change when the settings it leads to do not hold. An account that
/// may not run on a project is only a warning: a document holds no accounts, and
/// limiting one needs the project to be there. No turn runs until then, as
/// every one checks its account.
fn check(
    svc: &Services,
    documents: &[Document],
    before: &[String],
    out: &mut Applied,
) -> Result<()> {
    let settings = svc.settings.compose(&svc.store.stored()?);
    let new: Vec<&str> = settings
        .sources
        .problems
        .iter()
        .filter(|p| !before.contains(p))
        .map(String::as_str)
        .collect();
    if !new.is_empty() {
        bail!("{}", new.join("; "));
    }
    let next = Services {
        settings: Arc::new(settings),
        ..Services::clone(svc)
    };
    for project in documents.iter().flat_map(|d| &d.projects) {
        if let Some(project) = next.settings.project(&project.repo) {
            validate_project_agents(&next, project)?;
            for why in refused_accounts(&next, project)? {
                let what = &project.repo;
                out.warnings.push(format!(
                    "project {what}: its tickets block until its accounts are set on the web page: {why}"
                ));
            }
        }
    }
    Ok(())
}

impl Applied {
    /// Say what changed from `before` to `after`, by setting. A variable's
    /// value is never said.
    fn note<T: Serialize>(
        &mut self,
        what: &str,
        before: Option<&T>,
        after: Option<&T>,
    ) -> Result<()> {
        let Some(before) = before else {
            self.changes.push(format!("+ {what}"));
            return Ok(());
        };
        let fields = |value: &T| -> Result<BTreeMap<String, serde_json::Value>> {
            Ok(serde_json::from_value(serde_json::to_value(value)?)?)
        };
        let old = fields(before)?;
        let new = after.map(fields).transpose()?.unwrap_or_default();
        let keys: BTreeSet<&String> = old.keys().chain(new.keys()).collect();
        let text = |v: Option<&serde_json::Value>| {
            v.map_or_else(|| "(not set)".to_owned(), ToString::to_string)
        };
        let changed: Vec<String> = keys
            .into_iter()
            .filter(|k| old.get(*k) != new.get(*k))
            .map(|k| match k.as_str() {
                "env" => "env".to_owned(),
                _ => format!("{k}: {} -> {}", text(old.get(k)), text(new.get(k))),
            })
            .collect();
        if !changed.is_empty() {
            self.changes
                .push(format!("~ {what}: {}", changed.join("; ")));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
