//! Roles, resources, profiles and accounts: see `crate::agents`.

use super::{Store, now};
use crate::{
    agents::{
        Account, AccountSpec, BUILT_IN_ROLES, InUse, Profile, ProfileResource, ProfileSpec,
        Resource, ResourceKind, ResourceSpec, ResourceVersion, Role, RoleSpec, SignInMethod,
        profile_key, slug,
    },
    settings::{DriverKind, ReasoningEffort},
};
use anyhow::{Context, Result, anyhow, bail};
use rusqlite::{Connection, OptionalExtension, Row, params};

/// The tables whose ids `unique_id` may pick from.
#[derive(Clone, Copy)]
pub(super) enum Table {
    Roles,
    Resources,
    Profiles,
    Accounts,
    McpServers,
}

impl Table {
    const fn name(self) -> &'static str {
        match self {
            Self::Roles => "roles",
            Self::Resources => "resources",
            Self::Profiles => "profiles",
            Self::Accounts => "accounts",
            Self::McpServers => "mcp_servers",
        }
    }
}

/// `base`, or `base-2`, `base-3`... whichever is free. A profile id stays
/// taken while session costs name it, so a new profile never inherits a
/// deleted one's costs.
pub(super) fn unique_id(c: &Connection, table: Table, base: &str) -> Result<String> {
    let mut sql = format!("SELECT 1 FROM {} WHERE id = ?1", table.name());
    if matches!(table, Table::Profiles) {
        sql.push_str(
            " UNION ALL SELECT 1 FROM session_costs
              WHERE agent_profile = 'profile:' || ?1",
        );
    }
    for n in 1..1000 {
        let id = if n == 1 {
            base.to_owned()
        } else {
            format!("{base}-{n}")
        };
        let taken: Option<i64> = c.query_row(&sql, [&id], |r| r.get(0)).optional()?;
        if taken.is_none() {
            return Ok(id);
        }
    }
    bail!("no free id for {base}")
}

pub(super) fn json<T: serde::Serialize>(value: &T) -> Result<String> {
    Ok(serde_json::to_string(value)?)
}

fn enum_text<T: serde::Serialize>(value: T) -> Result<String> {
    match serde_json::to_value(value)? {
        serde_json::Value::String(s) => Ok(s),
        other => Err(anyhow!("not a name: {other}")),
    }
}

fn enum_from<T: serde::de::DeserializeOwned>(text: &str) -> Result<T> {
    serde_json::from_value(serde_json::Value::String(text.to_owned()))
        .with_context(|| format!("corrupt value {text}"))
}

pub(super) fn names(c: &Connection, sql: &str, id: &str) -> Result<Vec<String>> {
    let mut stmt = c.prepare(sql)?;
    let rows = stmt.query_map([id], |r| r.get(0))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

pub(super) fn ids(c: &Connection, sql: &str) -> Result<Vec<String>> {
    let mut stmt = c.prepare(sql)?;
    let rows = stmt.query_map([], |r| r.get(0))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Fail when a statement changed nothing because the id is unknown.
pub(super) fn found(changed: usize, what: &str, id: &str) -> Result<()> {
    if changed == 0 {
        bail!("no {what} {id}");
    }
    Ok(())
}

impl Store {
    /// Add the roles a new database starts with. A built-in role cannot be
    /// deleted, so one that is there is left as the operator edited it.
    pub(super) fn seed_roles(&self) -> Result<()> {
        self.with(|c| {
            for (name, description) in BUILT_IN_ROLES {
                let spec = RoleSpec {
                    name: name.to_owned(),
                    description: description.to_owned(),
                    ..RoleSpec::default()
                };
                let at = now();
                c.execute(
                    "INSERT OR IGNORE INTO roles (id, name, builtin, data, created_at, updated_at)
                     VALUES (?1, ?2, 1, ?3, ?4, ?4)",
                    params![slug(name), name, json(&spec)?, at],
                )?;
            }
            Ok(())
        })
    }
}

// Roles.
impl Store {
    pub fn roles(&self) -> Result<Vec<Role>> {
        let ids = self.with(|c| ids(c, "SELECT id FROM roles ORDER BY builtin DESC, name"))?;
        ids.iter()
            .filter_map(|id| self.role(id).transpose())
            .collect()
    }

    pub fn role(&self, id: &str) -> Result<Option<Role>> {
        self.with(|c| {
            let row = c
                .query_row(
                    "SELECT id, builtin, data, created_at, updated_at FROM roles WHERE id = ?1",
                    [id],
                    role_row,
                )
                .optional()?;
            let Some((id, builtin, data, created_at, updated_at)) = row else {
                return Ok(None);
            };
            let resources = names(
                c,
                "SELECT resource_id FROM role_resources WHERE role_id = ?1 ORDER BY resource_id",
                &id,
            )?;
            let mcp_servers = super::mcp::role_servers(c, &id)?;
            Ok(Some(Role {
                spec: serde_json::from_str(&data).context("corrupt role row")?,
                id,
                builtin,
                resources,
                mcp_servers,
                created_at,
                updated_at,
            }))
        })
    }

    pub fn create_role(&self, spec: &RoleSpec) -> Result<Role> {
        let id = self.with(|c| {
            let id = unique_id(c, Table::Roles, &slug(&spec.name))?;
            c.execute(
                "INSERT INTO roles (id, name, builtin, data, created_at, updated_at)
                 VALUES (?1, ?2, 0, ?3, ?4, ?4)",
                params![id, spec.name, json(spec)?, now()],
            )?;
            Ok(id)
        })?;
        self.role(&id)?.context("the role was not saved")
    }

    pub fn update_role(&self, id: &str, spec: &RoleSpec) -> Result<Role> {
        self.save_role(id, Some(spec), None)
    }

    /// Make exactly `resources` available to the role.
    pub fn set_role_resources(&self, id: &str, resources: &[String]) -> Result<Role> {
        self.save_role(id, None, Some(resources))
    }

    /// Save a role's spec, the resources it makes available, or both, in one
    /// transaction: nothing is saved when any part is refused.
    pub fn save_role(
        &self,
        id: &str,
        spec: Option<&RoleSpec>,
        resources: Option<&[String]>,
    ) -> Result<Role> {
        self.with(|c| {
            let tx = c.unchecked_transaction()?;
            exists(&tx, Table::Roles, id)?;
            if let Some(spec) = spec {
                tx.execute(
                    "UPDATE roles SET name = ?2, data = ?3 WHERE id = ?1",
                    params![id, spec.name, json(spec)?],
                )?;
            }
            if let Some(resources) = resources {
                tx.execute("DELETE FROM role_resources WHERE role_id = ?1", [id])?;
                for r in resources {
                    exists(&tx, Table::Resources, r)?;
                    tx.execute(
                        "INSERT OR IGNORE INTO role_resources (role_id, resource_id) VALUES (?1, ?2)",
                        params![id, r],
                    )?;
                }
            }
            tx.execute(
                "UPDATE roles SET updated_at = ?2 WHERE id = ?1",
                params![id, now()],
            )?;
            Ok(tx.commit()?)
        })?;
        self.role(id)?.context("the role was not saved")
    }

    /// Delete a custom role that no profile uses.
    pub fn delete_role(&self, id: &str) -> Result<()> {
        let role = self.role(id)?.with_context(|| format!("no role {id}"))?;
        if role.builtin {
            bail!(InUse(format!(
                "{} is a built-in role: edit it instead",
                role.spec.name
            )));
        }
        self.with(|c| {
            let users = names(c, "SELECT name FROM profiles WHERE role_id = ?1", id)?;
            if !users.is_empty() {
                bail!(InUse(format!(
                    "profiles use this role: {}",
                    users.join(", ")
                )));
            }
            c.execute("DELETE FROM role_resources WHERE role_id = ?1", [id])?;
            c.execute("DELETE FROM role_mcp_servers WHERE role_id = ?1", [id])?;
            c.execute("DELETE FROM roles WHERE id = ?1", [id])?;
            Ok(())
        })
    }
}

type RoleRow = (String, bool, String, String, String);

fn role_row(r: &Row<'_>) -> rusqlite::Result<RoleRow> {
    Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
}

pub(super) fn exists(c: &Connection, table: Table, id: &str) -> Result<()> {
    let sql = format!("SELECT 1 FROM {} WHERE id = ?1", table.name());
    let hit: Option<i64> = c.query_row(&sql, [id], |r| r.get(0)).optional()?;
    let what = match table {
        Table::Roles => "role",
        Table::Resources => "resource",
        Table::Profiles => "profile",
        Table::Accounts => "account",
        Table::McpServers => "MCP server",
    };
    found(usize::from(hit.is_some()), what, id)
}

// Resources.
const RESOURCE: &str = "SELECT r.id, r.kind, r.name, r.description, r.version, v.content, v.source,
       r.created_at, r.updated_at
  FROM resources r JOIN resource_versions v ON v.resource_id = r.id AND v.version = r.version";

fn resource_row(r: &Row<'_>) -> rusqlite::Result<(Resource, String)> {
    let kind: String = r.get(1)?;
    Ok((
        Resource {
            id: r.get(0)?,
            kind: ResourceKind::Skill,
            name: r.get(2)?,
            description: r.get(3)?,
            version: r.get(4)?,
            content: r.get(5)?,
            source: r.get(6)?,
            created_at: r.get(7)?,
            updated_at: r.get(8)?,
        },
        kind,
    ))
}

fn with_kind((mut resource, kind): (Resource, String)) -> Result<Resource> {
    resource.kind = ResourceKind::parse(&kind).with_context(|| format!("corrupt kind {kind}"))?;
    Ok(resource)
}

impl Store {
    /// Every resource at its current version, or those of one kind.
    pub fn resources(&self, kind: Option<ResourceKind>) -> Result<Vec<Resource>> {
        let rows: Vec<(Resource, String)> = self.with(|c| {
            let mut stmt = c.prepare(&format!(
                "{RESOURCE} WHERE ?1 = '' OR r.kind = ?1 ORDER BY r.kind, r.name"
            ))?;
            let rows = stmt.query_map([kind.map_or("", ResourceKind::as_str)], resource_row)?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })?;
        rows.into_iter().map(with_kind).collect()
    }

    pub fn resource(&self, id: &str) -> Result<Option<Resource>> {
        let row = self.with(|c| {
            Ok(
                c.query_row(&format!("{RESOURCE} WHERE r.id = ?1"), [id], resource_row)
                    .optional()?,
            )
        })?;
        row.map(with_kind).transpose()
    }

    /// A resource with the content and source of one of its versions; `None`
    /// when the resource or that version is gone.
    pub fn resource_at(&self, id: &str, version: i64) -> Result<Option<Resource>> {
        let row = self.with(|c| {
            Ok(c.query_row(
                "SELECT r.id, r.kind, r.name, r.description, v.version, v.content, v.source,
                        r.created_at, v.at
                   FROM resources r JOIN resource_versions v ON v.resource_id = r.id
                  WHERE r.id = ?1 AND v.version = ?2",
                params![id, version],
                resource_row,
            )
            .optional()?)
        })?;
        row.map(with_kind).transpose()
    }

    pub fn create_resource(&self, spec: &ResourceSpec) -> Result<Resource> {
        let kind = spec.kind.context("the resource needs a kind")?;
        let id = self.with(|c| {
            let tx = c.unchecked_transaction()?;
            let id = unique_id(&tx, Table::Resources, &slug(&spec.name))?;
            let at = now();
            tx.execute(
                "INSERT INTO resources (id, kind, name, description, version, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, 1, ?5, ?5)",
                params![id, kind.as_str(), spec.name, spec.description, at],
            )?;
            add_version(&tx, &id, 1, spec)?;
            tx.commit()?;
            Ok(id)
        })?;
        self.resource(&id)?.context("the resource was not saved")
    }

    /// Save a resource's name and description, and a new version when its
    /// content or source changed. Its kind never changes.
    pub fn update_resource(&self, id: &str, spec: &ResourceSpec) -> Result<Resource> {
        let current = self
            .resource(id)?
            .with_context(|| format!("no resource {id}"))?;
        if spec.kind.is_some_and(|k| k != current.kind) {
            bail!("a resource keeps its kind; create a new one instead");
        }
        let changed = spec.content != current.content || spec.source != current.source;
        let version = current.version + i64::from(changed);
        self.with(|c| {
            let tx = c.unchecked_transaction()?;
            if changed {
                add_version(&tx, id, version, spec)?;
            }
            tx.execute(
                "UPDATE resources SET name = ?2, description = ?3, version = ?4, updated_at = ?5
                 WHERE id = ?1",
                params![id, spec.name, spec.description, version, now()],
            )?;
            Ok(tx.commit()?)
        })?;
        self.resource(id)?.context("the resource was not saved")
    }

    /// Every version of a resource, newest first.
    pub fn resource_versions(&self, id: &str) -> Result<Vec<ResourceVersion>> {
        self.with(|c| {
            let mut stmt = c.prepare(
                "SELECT version, content, source, note, at FROM resource_versions
                 WHERE resource_id = ?1 ORDER BY version DESC",
            )?;
            let rows = stmt.query_map([id], |r| {
                Ok(ResourceVersion {
                    version: r.get(0)?,
                    content: r.get(1)?,
                    source: r.get(2)?,
                    note: r.get(3)?,
                    at: r.get(4)?,
                })
            })?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
    }

    /// The roles and profiles that use a resource, by name.
    pub fn resource_users(&self, id: &str) -> Result<Vec<String>> {
        self.with(|c| {
            let mut users = names(
                c,
                "SELECT 'role ' || r.name FROM role_resources x JOIN roles r ON r.id = x.role_id
                 WHERE x.resource_id = ?1 ORDER BY r.name",
                id,
            )?;
            users.extend(names(
                c,
                "SELECT DISTINCT 'profile ' || p.name FROM profile_resources x
                 JOIN profiles p ON p.id = x.profile_id WHERE x.resource_id = ?1 ORDER BY p.name",
                id,
            )?);
            Ok(users)
        })
    }

    /// Delete a resource, with its versions, that nothing uses.
    pub fn delete_resource(&self, id: &str) -> Result<()> {
        self.resource(id)?
            .with_context(|| format!("no resource {id}"))?;
        let users = self.resource_users(id)?;
        if !users.is_empty() {
            bail!(InUse(format!("in use by {}", users.join(", "))));
        }
        self.with(|c| {
            c.execute("DELETE FROM resource_versions WHERE resource_id = ?1", [id])?;
            c.execute("DELETE FROM resources WHERE id = ?1", [id])?;
            Ok(())
        })
    }
}

fn add_version(c: &Connection, id: &str, version: i64, spec: &ResourceSpec) -> Result<()> {
    c.execute(
        "INSERT INTO resource_versions (resource_id, version, content, source, note, at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![id, version, spec.content, spec.source, spec.note, now()],
    )?;
    Ok(())
}

// Profiles.
impl Store {
    pub fn profiles(&self) -> Result<Vec<Profile>> {
        let ids = self.with(|c| ids(c, "SELECT id FROM profiles ORDER BY name"))?;
        ids.iter()
            .filter_map(|id| self.profile(id).transpose())
            .collect()
    }

    pub fn profile(&self, id: &str) -> Result<Option<Profile>> {
        self.with(|c| {
            let row = c
                .query_row(
                    "SELECT id, name, role_id, runtime, model, account_id, created_at, updated_at, reasoning_effort
                     FROM profiles WHERE id = ?1",
                    [id],
                    profile_row,
                )
                .optional()?;
            let Some(mut profile) = row else {
                return Ok(None);
            };
            profile.resources = profile_resources(c, id)?;
            profile.mcp_servers = super::mcp::profile_servers(c, id)?;
            Ok(Some(profile))
        })
    }

    pub fn create_profile(&self, spec: &ProfileSpec) -> Result<Profile> {
        let id = self.with(|c| {
            let tx = c.unchecked_transaction()?;
            let id = unique_id(&tx, Table::Profiles, &slug(&spec.name))?;
            let at = now();
            tx.execute(
                "INSERT INTO profiles (id, name, role_id, runtime, model, account_id, reasoning_effort, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?8)",
                params![
                    id,
                    spec.name,
                    spec.role,
                    spec.runtime,
                    spec.model,
                    spec.account,
                    spec.reasoning_effort.map(ReasoningEffort::as_str),
                    at
                ],
            )?;
            save_profile_links(&tx, &id, spec)?;
            tx.commit()?;
            Ok(id)
        })?;
        self.profile(&id)?.context("the profile was not saved")
    }

    pub fn update_profile(&self, id: &str, spec: &ProfileSpec) -> Result<Profile> {
        self.with(|c| {
            let tx = c.unchecked_transaction()?;
            let changed = tx.execute(
                "UPDATE profiles SET name = ?2, role_id = ?3, runtime = ?4, model = ?5,
                 account_id = ?6, reasoning_effort = ?7, updated_at = ?8 WHERE id = ?1",
                params![
                    id,
                    spec.name,
                    spec.role,
                    spec.runtime,
                    spec.model,
                    spec.account,
                    spec.reasoning_effort.map(ReasoningEffort::as_str),
                    now()
                ],
            )?;
            found(changed, "profile", id)?;
            save_profile_links(&tx, id, spec)?;
            Ok(tx.commit()?)
        })?;
        self.profile(id)?.context("the profile was not saved")
    }

    /// Delete a profile; the caller checks that no project or ticket uses it.
    pub fn delete_profile(&self, id: &str) -> Result<()> {
        self.with(|c| {
            c.execute("DELETE FROM profile_resources WHERE profile_id = ?1", [id])?;
            c.execute(
                "DELETE FROM profile_mcp_servers WHERE profile_id = ?1",
                [id],
            )?;
            let changed = c.execute("DELETE FROM profiles WHERE id = ?1", [id])?;
            found(changed, "profile", id)
        })
    }

    /// The scopes, `project:<repo>` or `ticket:<id>`, that chose `agent`.
    pub fn agent_choosers(&self, agent: &str) -> Result<Vec<String>> {
        self.with(|c| {
            names(
                c,
                "SELECT scope FROM agent_choices WHERE agent = ?1 ORDER BY scope",
                agent,
            )
        })
    }
}

/// A profile's row, without its links.
fn profile_row(r: &Row<'_>) -> rusqlite::Result<Profile> {
    let id: String = r.get(0)?;
    Ok(Profile {
        key: profile_key(&id),
        id,
        name: r.get(1)?,
        role: r.get(2)?,
        runtime: r.get(3)?,
        model: r.get(4)?,
        account: r.get(5)?,
        resources: Vec::new(),
        mcp_servers: Vec::new(),
        created_at: r.get(6)?,
        updated_at: r.get(7)?,
        reasoning_effort: r
            .get::<_, Option<String>>(8)?
            .and_then(|s| s.parse::<ReasoningEffort>().ok()),
    })
}

fn profile_resources(c: &Connection, id: &str) -> Result<Vec<ProfileResource>> {
    let mut stmt = c.prepare(
        "SELECT resource_id, project, active FROM profile_resources
         WHERE profile_id = ?1 ORDER BY resource_id, project",
    )?;
    let rows = stmt.query_map([id], |r| {
        let project: String = r.get(1)?;
        Ok(ProfileResource {
            resource: r.get(0)?,
            project: (!project.is_empty()).then_some(project),
            active: r.get(2)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

fn save_profile_links(c: &Connection, id: &str, spec: &ProfileSpec) -> Result<()> {
    exists(c, Table::Roles, &spec.role)?;
    if let Some(account) = &spec.account {
        exists(c, Table::Accounts, account)?;
    }
    c.execute("DELETE FROM profile_resources WHERE profile_id = ?1", [id])?;
    for r in &spec.resources {
        exists(c, Table::Resources, &r.resource)?;
        c.execute(
            "INSERT OR REPLACE INTO profile_resources (profile_id, resource_id, project, active)
             VALUES (?1, ?2, ?3, ?4)",
            params![id, r.resource, r.project.as_deref().unwrap_or(""), r.active],
        )?;
    }
    super::mcp::save_profile_servers(c, id, &spec.mcp_servers)
}

// Accounts.
impl Store {
    pub fn accounts(&self) -> Result<Vec<Account>> {
        self.with(|c| {
            let mut stmt = c.prepare(
                "SELECT id, name, driver, method, created_at FROM accounts ORDER BY name",
            )?;
            let rows = stmt.query_map([], account_row)?;
            rows.map(|r| r.map_err(anyhow::Error::from).and_then(account))
                .collect()
        })
    }

    pub fn account(&self, id: &str) -> Result<Option<Account>> {
        self.with(|c| {
            c.query_row(
                "SELECT id, name, driver, method, created_at FROM accounts WHERE id = ?1",
                [id],
                account_row,
            )
            .optional()?
            .map(account)
            .transpose()
        })
    }

    pub fn create_account(&self, spec: &AccountSpec) -> Result<Account> {
        let id = self.with(|c| {
            let id = unique_id(c, Table::Accounts, &slug(&spec.name))?;
            c.execute(
                "INSERT INTO accounts (id, name, driver, method, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![
                    id,
                    spec.name,
                    enum_text(spec.driver)?,
                    enum_text(spec.method)?,
                    now()
                ],
            )?;
            Ok(id)
        })?;
        self.account(&id)?.context("the account was not saved")
    }

    pub fn rename_account(&self, id: &str, name: &str) -> Result<Account> {
        self.with(|c| {
            let changed = c.execute(
                "UPDATE accounts SET name = ?2 WHERE id = ?1",
                params![id, name],
            )?;
            found(changed, "account", id)
        })?;
        self.account(id)?.context("the account was not saved")
    }

    /// The projects account `id` may run on; empty: any project.
    pub fn account_projects(&self, id: &str) -> Result<Vec<String>> {
        self.with(|c| {
            names(
                c,
                "SELECT repo FROM account_projects WHERE account = ?1 ORDER BY repo",
                id,
            )
        })
    }

    /// Limit account `id` to `repos`; none lets it run on any project.
    pub fn set_account_projects(&self, id: &str, repos: &[String]) -> Result<()> {
        self.with(|c| {
            let tx = c.unchecked_transaction()?;
            tx.execute("DELETE FROM account_projects WHERE account = ?1", [id])?;
            for repo in repos {
                tx.execute(
                    "INSERT OR IGNORE INTO account_projects (account, repo) VALUES (?1, ?2)",
                    params![id, repo],
                )?;
            }
            tx.commit()?;
            Ok(())
        })
    }

    /// Delete an account that no profile uses.
    pub fn delete_account(&self, id: &str) -> Result<()> {
        self.with(|c| {
            let users = names(c, "SELECT name FROM profiles WHERE account_id = ?1", id)?;
            if !users.is_empty() {
                bail!(InUse(format!(
                    "profiles use this account: {}",
                    users.join(", ")
                )));
            }
            let changed = c.execute("DELETE FROM accounts WHERE id = ?1", [id])?;
            c.execute("DELETE FROM account_projects WHERE account = ?1", [id])?;
            found(changed, "account", id)
        })
    }
}

type AccountRow = (String, String, String, String, String);

fn account_row(r: &Row<'_>) -> rusqlite::Result<AccountRow> {
    Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
}

fn account((id, name, driver, method, created_at): AccountRow) -> Result<Account> {
    Ok(Account {
        id,
        name,
        driver: enum_from::<DriverKind>(&driver)?,
        method: enum_from::<SignInMethod>(&method)?,
        created_at,
    })
}

#[cfg(test)]
mod tests;
