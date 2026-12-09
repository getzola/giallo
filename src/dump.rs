use std::collections::HashSet;
use std::io::Read;
use std::path::Path;
use std::sync::{Arc, OnceLock};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::Registry;
use crate::error::GialloResult;
use crate::grammars::{CompiledGrammar, GrammarId};
use crate::registry::{GrammarEntry, Lazy, ThemeEntry};
use crate::scope::{ScopeRepository, lock_global_scope_repo, replace_global_scope_repo};

const BUILTIN_DATA: &[u8] = include_bytes!("../builtin.zst");
const ZSTD_LEVEL: i32 = 5;

fn encode<T: Serialize>(value: &T) -> Vec<u8> {
    let bitcode_data = bitcode::serialize(value).expect("failed to serialize bitcode");
    let blob =
        zstd::encode_all(bitcode_data.as_slice(), ZSTD_LEVEL).expect("failed to encode zstd");
    blob
}

fn decode<T: DeserializeOwned>(blob: &[u8]) -> T {
    let mut decoder = zstd::Decoder::new(blob).expect("failed to decode zst");
    let mut data = Vec::new();
    decoder
        .read_to_end(&mut data)
        .expect("failed to decode zst");
    bitcode::deserialize(&data).expect("failed to decode bitcode")
}

impl From<&GrammarEntry<Arc<Lazy<CompiledGrammar>>>> for GrammarEntry<Vec<u8>> {
    fn from(c: &GrammarEntry<Arc<Lazy<CompiledGrammar>>>) -> Self {
        let blob = encode(c.grammar.get());

        Self {
            name: c.name.clone(),
            scope_name: c.scope_name.clone(),
            aliases: c.aliases.clone(),
            inject_to: c.inject_to.clone(),
            grammar: blob,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct DumpedTheme {
    name: String,
    blob: Vec<u8>,
}

impl From<&ThemeEntry> for DumpedTheme {
    fn from(c: &ThemeEntry) -> Self {
        let blob = encode(c.theme.get());

        Self {
            name: c.name.clone(),
            blob,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub(crate) struct Dump {
    grammars: Vec<GrammarEntry<Vec<u8>>>,
    themes: Vec<DumpedTheme>,
    atoms: Vec<String>,
}

impl Dump {
    pub fn build(registry: &Registry) -> Self {
        let atoms = {
            let scope_repo = lock_global_scope_repo();
            scope_repo.atoms.clone()
        };
        let mut themes = registry.themes.values().collect::<Vec<_>>();
        themes.sort_by_key(|x| x.name.clone());

        Dump {
            grammars: registry.grammars.iter().map(From::from).collect(),
            themes: themes.into_iter().map(From::from).collect(),
            atoms,
        }
    }
}

/// All the dump related fn so we don't have to use feature flags in registry.rs and it's
/// smaller overall
impl Registry {
    /// Dump the registry + scope repository to a binary file that can be loaded later.
    pub fn dump(&mut self) -> Vec<u8> {
        self.link_grammars();
        let dump = Dump::build(self);
        bitcode::serialize(&dump).expect("failed to serialize bitcode")
    }

    /// Loads a registry from a binary dump.
    pub fn load(buf: &[u8]) -> GialloResult<Self> {
        let dump: Dump = bitcode::deserialize(buf)?;
        replace_global_scope_repo(ScopeRepository::from_atoms(dump.atoms));

        let mut registry = Registry::default();

        for (i, entry) in dump.grammars.into_iter().enumerate() {
            let id = GrammarId(i as u16);
            registry
                .grammar_id_by_scope_name
                .insert(entry.scope_name.to_lowercase(), id);
            registry
                .grammar_id_by_name
                .insert(entry.name.to_lowercase(), id);
            for alias in &entry.aliases {
                registry.grammar_id_by_name.insert(alias.clone(), id);
            }
            registry.injections_by_grammar.push(HashSet::new());
            registry.grammars.push(GrammarEntry {
                name: entry.name,
                scope_name: entry.scope_name,
                aliases: entry.aliases,
                inject_to: entry.inject_to,
                grammar: Arc::new(Lazy::from_blob(entry.grammar)),
            });
        }

        for theme in dump.themes {
            registry.themes.insert(
                theme.name.to_lowercase(),
                ThemeEntry {
                    name: theme.name,
                    theme: Arc::new(Lazy::from_blob(theme.blob)),
                },
            );
        }

        // Nothing is decoded so this only sets up the injections
        registry.link_grammars();

        Ok(registry)
    }

    /// Read a binary dump from giallo and load registry + scope repository from it
    pub fn load_from_file(path: impl AsRef<Path>) -> GialloResult<Self> {
        let buf = std::fs::read(path)?;
        Self::load(&buf)
    }

    /// Load the builtin registry containing all grammars and themes from grammars-themes
    pub fn builtin() -> GialloResult<Self> {
        Self::load(BUILTIN_DATA)
    }
}

impl<T: DeserializeOwned> crate::registry::Lazy<T> {
    pub fn from_blob(blob: Vec<u8>) -> Self {
        Self {
            value: OnceLock::new(),
            blob,
        }
    }

    pub fn get(&self) -> &T {
        self.value.get_or_init(|| decode(&self.blob))
    }
}
