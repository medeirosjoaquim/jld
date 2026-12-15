//! Collection registry: named collections under `$XDG_CONFIG_HOME/jld/`.
//!
//! Layout:
//!
//! ```text
//! $XDG_CONFIG_HOME/jld/
//!   collections/<name>.toml     # uuid, root, created
//!   schemas/<name>.toml         # human-readable copy of the schema in use
//! ```
//!
//! and the data under `$XDG_CACHE_HOME/jld/<uuid>/` (see [`Collection`]). Standard
//! home-directory fallbacks (`~/.config/jld`, `~/.cache/jld`) are applied by the
//! `directories` crate when the XDG variables are unset. Directories are created
//! owner-only.

use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::{Collection, EngineError, Result};

/// A collection definition.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CollectionDef {
    pub name: String,
    /// 32 hex characters.
    pub uuid: String,
    /// Canonical absolute root.
    pub root: String,
    /// Creation time, unix milliseconds.
    pub created: u64,
}

impl CollectionDef {
    pub fn uuid_bytes(&self) -> Result<[u8; 16]> {
        crate::uuid_from_hex(&self.uuid)
    }
}

/// The registry.
#[derive(Debug, Clone)]
pub struct Registry {
    config_dir: PathBuf,
    cache_dir: PathBuf,
}

pub fn validate_name(name: &str) -> Result<()> {
    let ok = !name.is_empty()
        && name.len() <= 64
        && !name.starts_with('.')
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.');
    if ok {
        Ok(())
    } else {
        Err(EngineError::Schema(jld_core::schema::SchemaError::Invalid(
            "collection name must be 1–64 chars of [A-Za-z0-9._-] and not start with '.'".into(),
        )))
    }
}

impl Registry {
    /// Registry using the platform's config/cache directories (`jld` application name).
    pub fn new() -> Result<Registry> {
        // The spec names `$XDG_CONFIG_HOME/jld` and `$XDG_CACHE_HOME/jld` explicitly with
        // "standard home-directory fallbacks". Honour the variables on every platform (the
        // `directories` crate ignores them outside Linux and would scatter data under
        // `~/Library` on macOS), then fall back to the platform default.
        let pd = directories::ProjectDirs::from("", "", "jld").ok_or_else(|| {
            EngineError::Other("cannot determine config/cache directories".into())
        })?;
        let xdg = |var: &str, fallback: &Path| -> PathBuf {
            match std::env::var_os(var) {
                Some(v) if !v.is_empty() && Path::new(&v).is_absolute() => {
                    PathBuf::from(v).join("jld")
                }
                _ => fallback.to_path_buf(),
            }
        };
        Ok(Registry {
            config_dir: xdg("XDG_CONFIG_HOME", pd.config_dir()),
            cache_dir: xdg("XDG_CACHE_HOME", pd.cache_dir()),
        })
    }

    pub fn with_dirs(config_dir: impl Into<PathBuf>, cache_dir: impl Into<PathBuf>) -> Registry {
        Registry {
            config_dir: config_dir.into(),
            cache_dir: cache_dir.into(),
        }
    }

    pub fn config_dir(&self) -> &Path {
        &self.config_dir
    }

    pub fn cache_dir(&self) -> &Path {
        &self.cache_dir
    }

    fn collections_dir(&self) -> PathBuf {
        self.config_dir.join("collections")
    }

    fn schemas_dir(&self) -> PathBuf {
        self.config_dir.join("schemas")
    }

    fn def_path(&self, name: &str) -> PathBuf {
        self.collections_dir().join(format!("{name}.toml"))
    }

    fn ensure_dirs(&self) -> Result<()> {
        std::fs::create_dir_all(self.collections_dir())?;
        std::fs::create_dir_all(self.schemas_dir())?;
        std::fs::create_dir_all(&self.cache_dir)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            for d in [
                self.config_dir.clone(),
                self.collections_dir(),
                self.schemas_dir(),
                self.cache_dir.clone(),
            ] {
                let _ = std::fs::set_permissions(d, std::fs::Permissions::from_mode(0o700));
            }
        }
        Ok(())
    }

    /// Create a collection: validate and copy the schema, record the canonical root, create
    /// the empty index. Fails if the name is already taken.
    pub fn add(
        &self,
        name: &str,
        root: &Path,
        schema: Option<&jld_core::schema::Schema>,
    ) -> Result<CollectionDef> {
        validate_name(name)?;
        if self.get(name).is_ok() {
            return Err(EngineError::Other(format!(
                "collection {name:?} already exists"
            )));
        }
        let schema = schema
            .cloned()
            .unwrap_or_else(jld_core::schema::Schema::default_schema);
        schema.validate()?;
        let root = std::fs::canonicalize(root).map_err(|e| {
            EngineError::Traversal(format!("cannot resolve root {}: {e}", root.display()))
        })?;
        self.ensure_dirs()?;
        let uuid = uuid::Uuid::new_v4();
        let uuid_bytes = *uuid.as_bytes();
        let created = crate::writer::now_ms();
        let def = CollectionDef {
            name: name.to_string(),
            uuid: uuid.simple().to_string(),
            root: root.to_string_lossy().to_string(),
            created,
        };
        let toml = format!(
            "name = {}\nuuid = {}\nroot = {}\ncreated = {created}\n",
            toml_quote(&def.name),
            toml_quote(&def.uuid),
            toml_quote(&def.root)
        );
        let tmp = self.def_path(name).with_extension("tmp");
        {
            let mut f = File::create(&tmp)?;
            f.write_all(toml.as_bytes())?;
            f.sync_all()?;
        }
        std::fs::rename(&tmp, self.def_path(name))?;
        {
            let mut f = File::create(self.schemas_dir().join(format!("{name}.toml")))?;
            f.write_all(schema.to_toml()?.as_bytes())?;
            f.sync_all()?;
        }
        Collection::create(&self.cache_dir, uuid_bytes, &schema)?;
        Ok(def)
    }

    /// Replace the schema copy kept for humans after a successful `rebuild --schema`.
    pub fn store_schema_copy(&self, name: &str, schema: &jld_core::schema::Schema) -> Result<()> {
        let mut f = File::create(self.schemas_dir().join(format!("{name}.toml")))?;
        f.write_all(schema.to_toml()?.as_bytes())?;
        f.sync_all()?;
        Ok(())
    }

    pub fn get(&self, name: &str) -> Result<CollectionDef> {
        validate_name(name)?;
        let p = self.def_path(name);
        let s = std::fs::read_to_string(&p).map_err(|_| {
            EngineError::CollectionNotFound(name.to_string(), "no such collection".into())
        })?;
        toml::from_str::<CollectionDef>(&s)
            .map_err(|e| EngineError::Corruption(format!("{}: {e}", p.display())))
    }

    pub fn list(&self) -> Result<Vec<CollectionDef>> {
        let mut out = Vec::new();
        let rd = match std::fs::read_dir(self.collections_dir()) {
            Ok(rd) => rd,
            Err(_) => return Ok(out),
        };
        for e in rd.flatten() {
            let p = e.path();
            if p.extension().and_then(|s| s.to_str()) != Some("toml") {
                continue;
            }
            if let Ok(s) = std::fs::read_to_string(&p)
                && let Ok(d) = toml::from_str::<CollectionDef>(&s)
            {
                out.push(d);
            }
        }
        out.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(out)
    }

    /// Remove a collection definition and its cached data.
    pub fn remove(&self, name: &str) -> Result<()> {
        let def = self.get(name)?;
        std::fs::remove_file(self.def_path(name))?;
        let _ = std::fs::remove_file(self.schemas_dir().join(format!("{name}.toml")));
        Collection::destroy(&self.cache_dir, &def.uuid_bytes()?)?;
        Ok(())
    }

    /// Open a collection by name.
    pub fn open(&self, name: &str) -> Result<Collection> {
        let def = self.get(name)?;
        Collection::open(&self.cache_dir, def.uuid_bytes()?)
    }

    /// Resolve a collection by name *or* by UUID.
    pub fn open_by_name_or_uuid(&self, name_or_uuid: &str) -> Result<Collection> {
        if let Ok(c) = self.open(name_or_uuid) {
            return Ok(c);
        }
        if let Ok(uuid) = crate::uuid_from_hex(name_or_uuid) {
            return Collection::open(&self.cache_dir, uuid);
        }
        Err(EngineError::CollectionNotFound(
            name_or_uuid.to_string(),
            "no such collection".into(),
        ))
    }
}

fn toml_quote(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}
