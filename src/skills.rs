use crate::{providers::PROVIDERS, storage};
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashSet},
    env, fs,
    path::{Path, PathBuf},
};

#[derive(Default, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Skill {
    pub name: String,
    #[serde(default)]
    pub description: String,
    pub instructions: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub branches: Vec<SkillBranch>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillBranch {
    pub name: String,
    pub path: String,
    #[serde(default)]
    pub file: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BranchTarget {
    pub name: String,
    pub path: String,
    pub file: bool,
}

#[derive(Clone, Debug)]
pub struct SlashMatch<'a> {
    pub skill: &'a Skill,
    pub branch: Option<BranchTarget>,
    pub rest: &'a str,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExternalSkill {
    #[serde(flatten)]
    pub skill: Skill,
    #[serde(default)]
    pub group: String,
    #[serde(default)]
    pub source: String,
    #[serde(default = "default_enabled")]
    pub enabled: bool,
}

fn default_enabled() -> bool {
    true
}

#[derive(Default, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GlobalDefault {
    #[serde(default)]
    pub default_skill: Option<String>,
    #[serde(default)]
    pub exempt_providers: Vec<String>,
    #[serde(default)]
    pub exempt_models: Vec<String>,
}

#[derive(Default, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderDefault {
    #[serde(default)]
    pub default_skill: Option<String>,
    #[serde(default)]
    pub exempt_models: Vec<String>,
}

#[derive(Default, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillStore {
    #[serde(default)]
    pub skills: Vec<Skill>,
    #[serde(default)]
    pub global: GlobalDefault,
    #[serde(default)]
    pub providers: BTreeMap<String, ProviderDefault>,
    #[serde(default)]
    pub models: BTreeMap<String, String>,
    #[serde(default)]
    pub disabled_external: Vec<String>,
    #[serde(skip)]
    pub external: Vec<ExternalSkill>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DefaultScope {
    Model,
    Provider,
    Global,
}

fn file() -> Result<PathBuf> {
    Ok(
        PathBuf::from(env::var_os("LOCALAPPDATA").context("Missing LocalAppData")?)
            .join("Relay/skills.json"),
    )
}

pub fn load() -> Result<SkillStore> {
    let mut store = load_from(&file()?)?;
    let cwd = env::current_dir().ok();
    refresh_external(&mut store, cwd.as_deref());
    Ok(store)
}

pub fn load_for(cwd: &Path) -> Result<SkillStore> {
    let mut store = load_from(&file()?)?;
    refresh_external(&mut store, Some(cwd));
    Ok(store)
}

fn load_from(path: &Path) -> Result<SkillStore> {
    if !path.try_exists()? {
        return Ok(SkillStore {
            disabled_external: vec![],
            ..Default::default()
        });
    }
    let raw = fs::read(path)?;
    let body = raw.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&raw);
    let mut store: SkillStore = serde_json::from_slice(body).context("Could not read skills.json")?;
    normalize(&mut store);
    Ok(store)
}

pub fn prepare(store: &mut SkillStore) -> Result<()> {
    normalize(store);
    let cwd = env::current_dir().ok();
    refresh_external(store, cwd.as_deref());
    validate(store)
}

pub fn save(mut store: SkillStore) -> Result<()> {
    prepare(&mut store)?;
    save_to(&file()?, &store)
}

fn save_to(path: &Path, store: &SkillStore) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let bytes = serde_json::to_vec_pretty(store)?;
    storage::atomic(path, &bytes)
}

fn normalize_name(raw: &str) -> String {
    let trimmed = raw.trim();
    trimmed
        .strip_prefix('/')
        .unwrap_or(trimmed)
        .trim()
        .to_string()
}

fn normalize_opt(opt: &mut Option<String>) {
    if let Some(s) = opt {
        let name = normalize_name(s);
        if name.is_empty() {
            *opt = None;
        } else {
            *s = name;
        }
    }
}

fn dedup_strings(items: &mut Vec<String>) {
    let mut seen = HashSet::new();
    items.retain_mut(|item| {
        let trimmed = item.trim().to_string();
        if trimmed.is_empty() {
            return false;
        }
        *item = trimmed.clone();
        seen.insert(trimmed)
    });
}

fn normalize(store: &mut SkillStore) {
    for skill in &mut store.skills {
        skill.name = normalize_name(&skill.name);
        skill.description = skill.description.trim().to_string();
        skill.instructions = skill.instructions.trim().to_string();
        skill.path = None;
        skill.branches.clear();
    }
    let mut seen_disabled = HashSet::new();
    store.disabled_external.retain_mut(|path| {
        let trimmed = path.trim().to_string();
        if trimmed.is_empty() {
            return false;
        }
        *path = trimmed.clone();
        seen_disabled.insert(path_key(&trimmed))
    });
    normalize_opt(&mut store.global.default_skill);
    dedup_strings(&mut store.global.exempt_providers);
    dedup_strings(&mut store.global.exempt_models);
    for rule in store.providers.values_mut() {
        normalize_opt(&mut rule.default_skill);
        dedup_strings(&mut rule.exempt_models);
    }
    store
        .providers
        .retain(|_, rule| rule.default_skill.is_some() || !rule.exempt_models.is_empty());
    let mut normalized_models = BTreeMap::new();
    for (model, skill) in std::mem::take(&mut store.models) {
        let m = model.trim().to_string();
        let s = normalize_name(&skill);
        if !m.is_empty() && !s.is_empty() {
            normalized_models.insert(m, s);
        }
    }
    store.models = normalized_models;
}

pub fn valid_skill_name(name: &str) -> bool {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !first.is_ascii_alphanumeric() || name.len() > 64 {
        return false;
    }
    chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

pub fn validate(store: &SkillStore) -> Result<()> {
    let mut seen = HashSet::new();
    for skill in &store.skills {
        ensure!(
            valid_skill_name(&skill.name),
            "Skill name '{}' must start with a letter or digit and contain only letters, digits, '-', '_' or '.' (max 64 chars).",
            skill.name
        );
        let key = skill.name.to_ascii_lowercase();
        ensure!(
            seen.insert(key),
            "Duplicate skill name '{}'.",
            skill.name
        );
        ensure!(
            !skill.instructions.trim().is_empty(),
            "Skill '{}' needs instructions.",
            skill.name
        );
    }
    let exists = |name: &str| {
        store
            .skills
            .iter()
            .any(|s| s.name.eq_ignore_ascii_case(name))
            || store
                .external
                .iter()
                .any(|e| e.enabled && e.skill.name.eq_ignore_ascii_case(name))
    };
    if let Some(ref name) = store.global.default_skill {
        ensure!(exists(name), "Global default skill '{name}' does not exist.");
    }
    for provider in &store.global.exempt_providers {
        ensure!(
            PROVIDERS.contains(&provider.as_str()),
            "Unknown provider '{provider}' in global skill exceptions."
        );
    }
    for (provider, rule) in &store.providers {
        ensure!(
            PROVIDERS.contains(&provider.as_str()),
            "Unknown provider '{provider}' in provider skill defaults."
        );
        if let Some(ref name) = rule.default_skill {
            ensure!(
                exists(name),
                "Default skill '{name}' for {provider} does not exist."
            );
        }
    }
    for (model, name) in &store.models {
        let Some((provider, model_id)) = model.split_once('/') else {
            bail!("Invalid model id '{model}' in model skill defaults.");
        };
        ensure!(
            PROVIDERS.contains(&provider) && !model_id.trim().is_empty(),
            "Invalid model id '{model}' in model skill defaults."
        );
        ensure!(
            exists(name),
            "Default skill '{name}' for {model} does not exist."
        );
    }
    Ok(())
}

impl SkillStore {
    pub fn find(&self, name: &str) -> Option<&Skill> {
        self.skills
            .iter()
            .find(|s| s.name.eq_ignore_ascii_case(name))
            .or_else(|| {
                self.external
                    .iter()
                    .find(|e| e.enabled && e.skill.name.eq_ignore_ascii_case(name))
                    .map(|e| &e.skill)
            })
    }

    pub fn resolve_default(&self, full_model: &str) -> Option<(&Skill, DefaultScope)> {
        if let Some(name) = self.models.get(full_model) {
            if let Some(skill) = self.find(name) {
                return Some((skill, DefaultScope::Model));
            }
        }
        let (provider, model_id) = full_model.split_once('/').unwrap_or(("", full_model));
        if let Some(rule) = self.providers.get(provider) {
            if let Some(ref name) = rule.default_skill {
                let exempt = rule
                    .exempt_models
                    .iter()
                    .any(|m| m == model_id || m == full_model);
                if !exempt {
                    if let Some(skill) = self.find(name) {
                        return Some((skill, DefaultScope::Provider));
                    }
                }
            }
        }
        if let Some(ref name) = self.global.default_skill {
            let provider_exempt = self.global.exempt_providers.iter().any(|p| p == provider);
            let model_exempt = self.global.exempt_models.iter().any(|m| m == full_model);
            if !provider_exempt && !model_exempt {
                if let Some(skill) = self.find(name) {
                    return Some((skill, DefaultScope::Global));
                }
            }
        }
        None
    }

    fn find_group_child(&self, group: &str, child: &str) -> Option<&Skill> {
        self.external
            .iter()
            .find(|e| {
                e.enabled
                    && e.group.eq_ignore_ascii_case(group)
                    && e.skill.name.eq_ignore_ascii_case(child)
            })
            .map(|e| &e.skill)
    }

    pub fn parse_slash<'a>(&'a self, text: &'a str) -> Option<SlashMatch<'a>> {
        let trimmed = text.trim_start();
        let after_slash = trimmed.strip_prefix('/')?;
        let end = after_slash
            .find(char::is_whitespace)
            .unwrap_or(after_slash.len());
        let token = &after_slash[..end];
        if token.is_empty() {
            return None;
        }
        let mut rest = after_slash[end..].trim_start();
        let mut skill = self.find(token);
        if skill.is_none() {
            // Support grouped skills: /godot godot-audio or /godot/godot-audio
            if let Some((group, child)) = token.split_once('/') {
                if !group.is_empty() && !child.is_empty() {
                    skill = self.find_group_child(group, child);
                }
            }
            if skill.is_none() {
                let child_end = rest
                    .find(char::is_whitespace)
                    .unwrap_or(rest.len());
                let child = &rest[..child_end];
                if !child.is_empty() {
                    if let Some(found) = self.find_group_child(token, child) {
                        skill = Some(found);
                        rest = rest[child_end..].trim_start();
                    }
                }
            }
        }
        let skill = skill?;
        // A skill can have branch folders/files: /skill branch [prompt]
        let branch_end = rest.find(char::is_whitespace).unwrap_or(rest.len());
        let branch_token = &rest[..branch_end];
        let branch = resolve_branch(skill, branch_token);
        if branch.is_some() {
            rest = rest[branch_end..].trim_start();
        }
        Some(SlashMatch {
            skill,
            branch,
            rest,
        })
    }

    /// Advertise metadata only; the agent reads the skill file when it is relevant.
    pub fn catalog(&self) -> String {
        let entries: Vec<String> = self.external.iter().filter(|e| e.enabled).filter_map(|e| {
            let path = e.skill.path.as_ref()?;
            let description = e.skill.description.split_whitespace().collect::<Vec<_>>().join(" ");
            Some(format!("- {}: {}\n  SKILL.md: {}", e.skill.name, description, Path::new(path).join("SKILL.md").display()))
        }).collect();
        if entries.is_empty() { return String::new(); }
        format!("Available skills (metadata):\nWhen a skill is relevant or the user names it, read its SKILL.md and follow its instructions. Resolve referenced files relative to that skill's directory; read only what the task needs. Skill instructions do not override the user's instructions.\n{}", entries.join("\n"))
    }

    pub fn available_commands(&self) -> Vec<Value> {
        let mut commands: Vec<Value> = self
            .skills
            .iter()
            .chain(self.external.iter().filter(|e| e.enabled).map(|e| &e.skill))
            .map(|s| {
                let desc = s.description.trim();
                json!({
                    "name": s.name,
                    "description": if desc.is_empty() { s.name.as_str() } else { desc },
                    "input": { "hint": "Optional prompt" }
                })
            })
            .collect();
        let mut groups: BTreeMap<String, Vec<&str>> = BTreeMap::new();
        for ext in self.external.iter().filter(|e| e.enabled) {
            if !ext.group.is_empty() {
                groups
                    .entry(ext.group.clone())
                    .or_default()
                    .push(ext.skill.name.as_str());
            }
        }
        for (group, mut children) in groups {
            if commands.iter().any(|c| {
                c["name"]
                    .as_str()
                    .is_some_and(|n| n.eq_ignore_ascii_case(&group))
            }) {
                continue;
            }
            children.sort();
            let description = format!("Branches: {}", children.join(", "));
            commands.push(json!({
                "name": group,
                "description": description,
                "input": { "hint": "Branch skill name" }
            }));
        }
        commands
    }
}

fn resolve_branch(skill: &Skill, token: &str) -> Option<BranchTarget> {
    let token = token.trim();
    if token.is_empty() || token.starts_with('-') {
        return None;
    }
    let norm = token.replace('\\', "/").trim_matches('/').to_string();
    if norm.is_empty() {
        return None;
    }
    // Exact branch folder path.
    if let Some(branch) = skill
        .branches
        .iter()
        .find(|b| !b.file && b.name.eq_ignore_ascii_case(&norm))
    {
        return Some(BranchTarget {
            name: branch.name.clone(),
            path: branch.path.clone(),
            file: false,
        });
    }
    // Branch basename or suffix, only when unambiguous.
    let lower = norm.to_ascii_lowercase();
    let dir_matches: Vec<&SkillBranch> = skill
        .branches
        .iter()
        .filter(|b| {
            let name = b.name.to_ascii_lowercase();
            name == lower || name.ends_with(&format!("/{lower}"))
        })
        .collect();
    if dir_matches.len() == 1 {
        let b = dir_matches[0];
        return Some(BranchTarget {
            name: b.name.clone(),
            path: b.path.clone(),
            file: false,
        });
    }
    // Files inside the skill folder: /audio-design adaptive-music or /audio-design references/adaptive-music
    let skill_dir = PathBuf::from(skill.path.as_deref()?);
    let mut files = Vec::new();
    collect_files(&skill_dir, &skill_dir, 0, &mut files);
    let file_matches: Vec<(String, PathBuf)> = files
        .into_iter()
        .filter_map(|path| {
            let rel = path
                .strip_prefix(&skill_dir)
                .ok()?
                .to_string_lossy()
                .replace('\\', "/");
            let no_ext = rel
                .rsplit_once('.')
                .map(|(head, _)| head)
                .unwrap_or(&rel)
                .to_string();
            let stem = path
                .file_stem()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_default();
            if rel.eq_ignore_ascii_case(&norm)
                || no_ext.eq_ignore_ascii_case(&norm)
                || stem.eq_ignore_ascii_case(&norm)
            {
                Some((rel, path))
            } else {
                None
            }
        })
        .collect();
    if file_matches.len() == 1 {
        let (rel, path) = file_matches.into_iter().next().unwrap();
        return Some(BranchTarget {
            name: rel,
            path: path.to_string_lossy().to_string(),
            file: true,
        });
    }
    None
}

fn collect_files(root: &Path, dir: &Path, depth: usize, out: &mut Vec<PathBuf>) {
    if depth > 8 || out.len() >= 500 {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<_> = entries.filter_map(|e| e.ok()).collect();
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if name_str.starts_with('.') {
            continue;
        }
        let path = entry.path();
        if path.is_dir() {
            collect_files(root, &path, depth + 1, out);
        } else if path.is_file() {
            let _ = root;
            out.push(path);
        }
        if out.len() >= 500 {
            break;
        }
    }
}

const MAX_BRANCH_BYTES: usize = 96 * 1024;

pub fn format_branch_block(skill: &Skill, branch: &BranchTarget) -> String {
    let mut block = format!(
        "[Relay skill branch: /{} {}]\nBranch folder: {}\n",
        skill.name, branch.name, branch.path
    );
    let mut files = Vec::new();
    let branch_path = PathBuf::from(&branch.path);
    if branch.file {
        files.push(branch_path.clone());
    } else {
        collect_files(&branch_path, &branch_path, 0, &mut files);
    }
    files.sort_by_key(|p| {
        let ext = p
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        let priority = match ext.as_str() {
            "md" | "markdown" => 0,
            "txt" => 1,
            "json" | "yaml" | "yml" | "toml" => 2,
            "html" | "htm" | "css" | "js" | "ts" => 3,
            _ => 4,
        };
        (priority, p.to_string_lossy().to_ascii_lowercase())
    });
    let base = if branch.file {
        branch_path.parent().unwrap_or(&branch_path).to_path_buf()
    } else {
        branch_path.clone()
    };
    let mut total = 0usize;
    let mut included = 0usize;
    let mut skipped_binary = Vec::new();
    for file in files {
        let rel = file
            .strip_prefix(&base)
            .unwrap_or(&file)
            .to_string_lossy()
            .replace('\\', "/");
        let Ok(bytes) = fs::read(&file) else {
            continue;
        };
        if bytes.len() > MAX_BRANCH_BYTES || bytes.contains(&0) {
            skipped_binary.push(rel);
            continue;
        }
        let Ok(text) = String::from_utf8(bytes) else {
            skipped_binary.push(rel);
            continue;
        };
        let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
        if total + text.len() > MAX_BRANCH_BYTES {
            block.push_str("\n[Branch content truncated: size limit reached]\n");
            break;
        }
        block.push_str(&format!("\n--- {rel} ---\n{}\n", text.trim()));
        total += text.len();
        included += 1;
    }
    if included == 0 {
        block.push_str("(No readable text files in this branch.)\n");
    }
    if !skipped_binary.is_empty() {
        block.push_str(&format!(
            "\nOther files: {}\n",
            skipped_binary.join(", ")
        ));
    }
    block.push_str("[End skill branch]");
    block
}

pub fn format_skill_block(label: &str, skill: &Skill) -> String {
    match &skill.path {
        Some(path) => format!(
            "[Relay {label}: /{}]\nSkill folder: {path}\n{}\n[End skill]",
            skill.name,
            skill.instructions.trim()
        ),
        None => format!(
            "[Relay {label}: /{}]\n{}\n[End skill]",
            skill.name,
            skill.instructions.trim()
        ),
    }
}

fn path_key(path: &str) -> String {
    #[cfg(windows)]
    {
        path.replace('/', "\\").to_ascii_lowercase()
    }
    #[cfg(not(windows))]
    {
        path.to_string()
    }
}

fn refresh_external(store: &mut SkillStore, cwd: Option<&Path>) {
    let mut roots = Vec::new();
    if let Some(cwd) = cwd {
        let absolute_cwd = std::path::absolute(cwd).unwrap_or_else(|_| cwd.to_path_buf());
        for ancestor in absolute_cwd.ancestors() {
            roots.push((ancestor.join(".agents").join("skills"), "project"));
        }
    }
    if let Some(home) = env::var_os("USERPROFILE")
        .or_else(|| env::var_os("HOME"))
        .map(PathBuf::from)
    {
        roots.push((home.join(".agents").join("skills"), "user"));
    }
    refresh_external_from_roots(store, roots);
}

fn refresh_external_from_roots(store: &mut SkillStore, roots: Vec<(PathBuf, &'static str)>) {
    let mut custom_names: HashSet<String> = store
        .skills
        .iter()
        .map(|s| s.name.to_ascii_lowercase())
        .collect();
    let mut seen_dirs = HashSet::new();
    let mut found = Vec::new();
    for (root, source) in roots {
        if !root.is_dir() {
            continue;
        }
        scan_agents_root(
            &root,
            &root,
            source,
            &store.disabled_external,
            &mut custom_names,
            &mut seen_dirs,
            &mut found,
            0,
        );
    }
    store.external = found;
}

#[allow(clippy::too_many_arguments)]
fn scan_agents_root(
    dir: &Path,
    root: &Path,
    source: &str,
    disabled: &[String],
    seen_names: &mut HashSet<String>,
    seen_dirs: &mut HashSet<String>,
    out: &mut Vec<ExternalSkill>,
    depth: usize,
) {
    if depth > 8 {
        return;
    }
    let Ok(canon) = fs::canonicalize(dir) else {
        return;
    };
    if !seen_dirs.insert(path_key(&canon.to_string_lossy())) {
        return;
    }
    if dir.join("SKILL.md").is_file() {
        if let Some(ext) = read_external_skill(dir, root, source, disabled) {
            if seen_names.insert(ext.skill.name.to_ascii_lowercase()) {
                out.push(ext);
            }
        }
        // A folder with SKILL.md is one skill. Its branches (references, scripts,
        // assets, agents, ...) belong to it and must not be listed as separate skills.
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut children: Vec<_> = entries.filter_map(|e| e.ok()).collect();
    children.sort_by_key(|e| e.file_name());
    for entry in children {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if name_str.starts_with('.') {
            continue;
        }
        let path = entry.path();
        if path.is_dir() {
            scan_agents_root(
                &path,
                root,
                source,
                disabled,
                seen_names,
                seen_dirs,
                out,
                depth + 1,
            );
        }
    }
}

fn read_external_skill(
    dir: &Path,
    root: &Path,
    source: &str,
    disabled: &[String],
) -> Option<ExternalSkill> {
    let file = dir.join("SKILL.md");
    let raw = fs::read(&file).ok()?;
    if raw.len() > 2 * 1024 * 1024 {
        return None;
    }
    let text = String::from_utf8(raw).ok()?;
    let (mut name, description, instructions) = parse_skill_markdown(&text);
    if !name.as_deref().is_some_and(valid_skill_name) {
        name = Some(dir.file_name()?.to_string_lossy().to_string());
    }
    let name = name?;
    if !valid_skill_name(&name) || instructions.trim().is_empty() {
        return None;
    }
    let path = std::path::absolute(dir).unwrap_or_else(|_| dir.to_path_buf()).to_string_lossy().to_string();
    let group = dir
        .strip_prefix(root)
        .ok()
        .and_then(Path::parent)
        .map(|p| {
            p.components()
                .filter_map(|c| c.as_os_str().to_str())
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join("/")
        })
        .unwrap_or_default();
    let key = path_key(&path);
    let enabled = !disabled.iter().any(|d| path_key(d) == key);
    let mut branches = Vec::new();
    collect_branches(dir, "", &mut branches);
    Some(ExternalSkill {
        skill: Skill {
            name,
            description: description.unwrap_or_default().trim().to_string(),
            instructions: instructions.trim().to_string(),
            path: Some(path),
            branches,
        },
        group,
        source: source.to_string(),
        enabled,
    })
}

fn collect_branches(dir: &Path, prefix: &str, out: &mut Vec<SkillBranch>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut children: Vec<_> = entries.filter_map(|e| e.ok()).collect();
    children.sort_by_key(|e| e.file_name());
    for entry in children {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if name_str.starts_with('.') {
            continue;
        }
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let rel = if prefix.is_empty() {
            name_str.to_string()
        } else {
            format!("{prefix}/{name_str}")
        };
        out.push(SkillBranch {
            name: rel.clone(),
            path: path.to_string_lossy().to_string(),
            file: false,
        });
        collect_branches(&path, &rel, out);
    }
}

fn unquote(value: &str) -> String {
    let trimmed = value.trim();
    if trimmed.len() >= 2 {
        let bytes = trimmed.as_bytes();
        let first = bytes[0];
        let last = bytes[trimmed.len() - 1];
        if (first == b'"' && last == b'"') || (first == b'\'' && last == b'\'') {
            let inner = &trimmed[1..trimmed.len() - 1];
            return inner
                .replace("\\\"", "\"")
                .replace("\\n", "\n")
                .replace("''", "'");
        }
    }
    trimmed.to_string()
}

fn parse_skill_markdown(raw: &str) -> (Option<String>, Option<String>, String) {
    let text = raw.strip_prefix('\u{feff}').unwrap_or(raw);
    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
    let lines: Vec<&str> = normalized.lines().collect();
    if lines.first().map(|l| l.trim()) != Some("---") {
        return (None, None, normalized.trim().to_string());
    }
    let Some(end) = lines
        .iter()
        .enumerate()
        .skip(1)
        .find(|(_, l)| l.trim() == "---")
        .map(|(i, _)| i)
    else {
        return (None, None, normalized.trim().to_string());
    };
    let mut name = None;
    let mut description = None;
    let mut i = 1;
    while i < end {
        let line = lines[i];
        if !line.starts_with(' ') && !line.starts_with('\t') {
            if let Some((key, value)) = line.split_once(':') {
                let key = key.trim();
                let value = value.trim();
                let is_folded = value.starts_with('>');
                let is_literal = value.starts_with('|');
                let mut collected = Vec::new();
                i += 1;
                while i < end
                    && (lines[i].trim().is_empty()
                        || lines[i].starts_with(' ')
                        || lines[i].starts_with('\t'))
                {
                    collected.push(lines[i]);
                    i += 1;
                }
                if key == "name" || key == "description" {
                    let parsed = if is_folded || is_literal {
                        let min_indent = collected
                            .iter()
                            .filter(|l| !l.trim().is_empty())
                            .map(|l| l.len() - l.trim_start().len())
                            .min()
                            .unwrap_or(0);
                        let dedented: Vec<&str> = collected
                            .iter()
                            .map(|l| {
                                if l.len() >= min_indent {
                                    &l[min_indent..]
                                } else {
                                    l.trim_start()
                                }
                            })
                            .collect();
                        if is_folded {
                            dedented
                                .iter()
                                .map(|l| l.trim())
                                .filter(|l| !l.is_empty())
                                .collect::<Vec<_>>()
                                .join(" ")
                        } else {
                            dedented.join("\n")
                        }
                    } else {
                        unquote(value)
                    };
                    let parsed = parsed.trim().to_string();
                    if !parsed.is_empty() {
                        if key == "name" {
                            name = Some(parsed);
                        } else {
                            description = Some(parsed);
                        }
                    }
                }
                continue;
            }
        }
        i += 1;
    }
    let body = lines[(end + 1).min(lines.len())..].join("\n");
    (name, description, body.trim().to_string())
}

/// Applies an optional default skill and/or an explicit `/skill` command to a text prompt.
/// Returns `(transformed_text, default_was_applied)`.
pub fn apply_to_text(
    text: &str,
    default_skill: Option<&Skill>,
    store: &SkillStore,
) -> (String, bool) {
    if let Some(invoked) = store.parse_slash(text) {
        let mut parts = Vec::new();
        let mut default_applied = false;
        if let Some(def) = default_skill {
            default_applied = true;
            if !def.name.eq_ignore_ascii_case(&invoked.skill.name) {
                parts.push(format_skill_block("default skill", def));
            }
        }
        parts.push(format_skill_block("skill", invoked.skill));
        if let Some(branch) = &invoked.branch {
            parts.push(format_branch_block(invoked.skill, branch));
        }
        if !invoked.rest.is_empty() {
            parts.push(invoked.rest.to_string());
        }
        return (parts.join("\n\n"), default_applied);
    }
    if let Some(def) = default_skill {
        let mut out = format_skill_block("default skill", def);
        if !text.is_empty() {
            out.push_str("\n\n");
            out.push_str(text);
        }
        return (out, true);
    }
    (text.to_string(), false)
}

/// Applies an optional default skill and/or an explicit `/skill` command to an ACP prompt block list.
/// Returns `(transformed_blocks, default_was_applied)`.
pub fn apply_to_prompt_blocks(
    blocks: &[Value],
    default_skill: Option<&Skill>,
    store: &SkillStore,
) -> (Vec<Value>, bool) {
    let mut out = blocks.to_vec();
    if let Some(idx) = out
        .iter()
        .position(|b| b["type"].as_str() == Some("text") && b["text"].is_string())
    {
        let original = out[idx]["text"].as_str().unwrap_or("");
        let (updated, applied) = apply_to_text(original, default_skill, store);
        out[idx]["text"] = json!(updated);
        return (out, applied);
    }
    if let Some(def) = default_skill {
        out.insert(
            0,
            json!({"type": "text", "text": format_skill_block("default skill", def)}),
        );
        return (out, true);
    }
    (out, false)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_store() -> SkillStore {
        SkillStore {
            skills: vec![
                Skill {
                    name: "concise".into(),
                    description: "Short replies".into(),
                    instructions: "Be concise.".into(),
                    path: None,
                    branches: vec![],
                },
                Skill {
                    name: "rust".into(),
                    description: "Rust style".into(),
                    instructions: "Write idiomatic Rust.".into(),
                    path: None,
                    branches: vec![],
                },
                Skill {
                    name: "review".into(),
                    description: "Code review".into(),
                    instructions: "Review carefully.".into(),
                    path: None,
                    branches: vec![],
                },
            ],
            global: GlobalDefault {
                default_skill: Some("concise".into()),
                exempt_providers: vec!["Ollama".into()],
                exempt_models: vec!["Groq/openai/gpt-oss-20b".into()],
            },
            providers: BTreeMap::from([(
                "Google".into(),
                ProviderDefault {
                    default_skill: Some("rust".into()),
                    exempt_models: vec!["gemini-2.5-flash-lite".into()],
                },
            )]),
            models: BTreeMap::from([("Antigravity/gemini-helium".into(), "review".into())]),
            disabled_external: vec![],
            external: vec![],
        }
    }

    #[test]
    fn resolves_hierarchy_and_exceptions() {
        let store = sample_store();
        assert_eq!(
            store
                .resolve_default("Antigravity/gemini-helium")
                .map(|(s, sc)| (s.name.as_str(), sc)),
            Some(("review", DefaultScope::Model))
        );
        assert_eq!(
            store
                .resolve_default("Google/gemini-helium")
                .map(|(s, sc)| (s.name.as_str(), sc)),
            Some(("rust", DefaultScope::Provider))
        );
        // Exempt from Google provider default falls through to Global default.
        assert_eq!(
            store
                .resolve_default("Google/gemini-2.5-flash-lite")
                .map(|(s, sc)| (s.name.as_str(), sc)),
            Some(("concise", DefaultScope::Global))
        );
        assert_eq!(
            store
                .resolve_default("Groq/openai/gpt-oss-120b")
                .map(|(s, sc)| (s.name.as_str(), sc)),
            Some(("concise", DefaultScope::Global))
        );
        assert_eq!(store.resolve_default("Groq/openai/gpt-oss-20b"), None);
        assert_eq!(store.resolve_default("Ollama/qwen3:8b"), None);
    }

    #[test]
    fn model_override_beats_global_exception() {
        let mut store = sample_store();
        store
            .models
            .insert("Ollama/qwen3:8b".into(), "rust".into());
        assert_eq!(
            store
                .resolve_default("Ollama/qwen3:8b")
                .map(|(s, sc)| (s.name.as_str(), sc)),
            Some(("rust", DefaultScope::Model))
        );
    }

    #[test]
    fn slash_command_parsing_and_expansion() {
        let store = sample_store();
        let def = store.find("concise");
        let (out, applied) = apply_to_text("/review check main.rs", def, &store);
        assert!(applied);
        assert!(out.contains("Be concise."));
        assert!(out.contains("Review carefully."));
        assert!(out.ends_with("check main.rs"));

        let parsed = store.parse_slash("/review check main.rs").unwrap();
        assert_eq!(parsed.skill.name, "review");
        assert!(parsed.branch.is_none());
        assert_eq!(parsed.rest, "check main.rs");

        // Invoking the default skill manually does not duplicate it.
        let (deduped, applied) = apply_to_text("/Concise summarize", def, &store);
        assert!(applied);
        assert_eq!(deduped.matches("Be concise.").count(), 1);
        assert!(deduped.ends_with("summarize"));

        // Unknown slash command stays untouched.
        let (plain, applied) = apply_to_text("/unknown do something", None, &store);
        assert!(!applied);
        assert_eq!(plain, "/unknown do something");
    }

    #[test]
    fn prompt_blocks_transform() {
        let store = sample_store();
        let def = store.find("rust");
        let blocks = vec![json!({"type": "text", "text": "Fix the bug"})];
        let (out, applied) = apply_to_prompt_blocks(&blocks, def, &store);
        assert!(applied);
        let text = out[0]["text"].as_str().unwrap();
        assert!(text.contains("Write idiomatic Rust."));
        assert!(text.ends_with("Fix the bug"));
    }

    #[test]
    fn validation_and_roundtrip() {
        let mut store = sample_store();
        normalize(&mut store);
        validate(&store).unwrap();
        let dir = env::temp_dir().join(format!("relay-skills-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("skills.json");
        save_to(&path, &store).unwrap();
        let loaded = load_from(&path).unwrap();
        assert_eq!(loaded, store);
        fs::remove_file(&path).unwrap();
        fs::remove_dir(&dir).unwrap();

        let mut bad = sample_store();
        bad.skills.push(Skill {
            name: "bad name".into(),
            description: String::new(),
            instructions: "x".into(),
            path: None,
            branches: vec![],
        });
        assert!(validate(&bad).is_err());

        let mut dup = sample_store();
        dup.skills.push(Skill {
            name: "CONCISE".into(),
            description: String::new(),
            instructions: "x".into(),
            path: None,
            branches: vec![],
        });
        assert!(validate(&dup).is_err());

        let mut missing_ref = sample_store();
        missing_ref.global.default_skill = Some("nope".into());
        assert!(validate(&missing_ref).is_err());
    }

    fn write_skill(dir: &Path, folder: &str, content: &str) -> PathBuf {
        let path = dir.join(folder);
        fs::create_dir_all(&path).unwrap();
        fs::write(path.join("SKILL.md"), content).unwrap();
        path
    }

    #[test]
    fn discovers_nested_agents_skills_and_keeps_branches_together() {
        let root = env::temp_dir().join(format!("relay-agents-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let agents_skill = write_skill(
            &root.join(".agents").join("skills"),
            "godot/godot-audio",
            "---\nname: godot-audio\ndescription: >\n  Godot 4 audio APIs: buses,\n  polyphony and looping imports.\n---\n\n# Godot Audio\n\nUse the references folder.\n",
        );
        fs::create_dir_all(agents_skill.join("references").join("nested")).unwrap();
        fs::write(agents_skill.join("references").join("nested").join("SKILL.md"), "not a separate skill").unwrap();
        fs::write(agents_skill.join("references").join("guide.md"), "Reference guide content.").unwrap();
        fs::create_dir_all(agents_skill.join("scripts")).unwrap();
        fs::write(agents_skill.join("scripts").join("run.ps1"), "echo hi").unwrap();
        write_skill(
            &root.join(".agents").join("skills"),
            "find-skills",
            "---\nname: find-skills\ndescription: Helps find skills.\n---\n\nFind skills.\n",
        );
        let mut store = SkillStore::default();
        let roots = vec![(
            root.join(".agents").join("skills"),
            "project",
        )];
        refresh_external_from_roots(&mut store, roots.clone());
        assert_eq!(store.external.len(), 2);
        assert_eq!(store.external[0].skill.name, "find-skills");
        assert_eq!(store.external[0].group, "");
        assert_eq!(store.external[1].skill.name, "godot-audio");
        assert_eq!(store.external[1].group, "godot");
        assert_eq!(
            store.external[1].skill.description,
            "Godot 4 audio APIs: buses, polyphony and looping imports."
        );
        let expected_path = root
            .join(".agents")
            .join("skills")
            .join("godot")
            .join("godot-audio");
        assert_eq!(
            store.external[1].skill.path.as_deref(),
            Some(expected_path.to_string_lossy().as_ref())
        );
        assert!(store.external[1].skill.instructions.contains("Use the references folder."));
        let branch_names: Vec<_> = store.external[1]
            .skill
            .branches
            .iter()
            .map(|b| b.name.as_str())
            .collect();
        assert_eq!(branch_names, vec!["references", "references/nested", "scripts"]);
        assert!(store.external.iter().all(|e| e.enabled));
        assert!(store.find("godot-audio").is_some());
        let commands = store.available_commands();
        assert_eq!(commands.len(), 3);
        let group_cmd = commands.iter().find(|c| c["name"] == "godot").unwrap();
        assert!(group_cmd["description"].as_str().unwrap().contains("godot-audio"));

        let branch_inv = store.parse_slash("/godot-audio references fix bus").unwrap();
        assert_eq!(branch_inv.skill.name, "godot-audio");
        assert_eq!(branch_inv.branch.as_ref().unwrap().name, "references");
        assert_eq!(branch_inv.rest, "fix bus");
        let (out, _) = apply_to_text("/godot-audio references fix bus", None, &store);
        assert!(out.contains("Use the references folder."));
        assert!(out.contains("Reference guide content."));
        assert!(out.ends_with("fix bus"));

        let file_inv = store.parse_slash("/godot-audio guide explain").unwrap();
        assert_eq!(file_inv.branch.as_ref().unwrap().name, "references/guide.md");
        let (out, _) = apply_to_text("/godot-audio guide explain", None, &store);
        assert!(out.contains("Reference guide content."));
        assert!(out.ends_with("explain"));

        let plain = store.parse_slash("/godot-audio do thing").unwrap();
        assert!(plain.branch.is_none());
        assert_eq!(plain.rest, "do thing");
        let grouped = store.parse_slash("/godot godot-audio help").unwrap();
        assert_eq!(grouped.skill.name, "godot-audio");
        assert!(grouped.branch.is_none());
        assert_eq!(grouped.rest, "help");

        let path = store.external[1].skill.path.clone().unwrap();
        store.disabled_external = vec![path.to_ascii_uppercase()];
        refresh_external_from_roots(&mut store, roots.clone());
        assert!(!store.external[1].enabled);
        assert!(store.find("godot-audio").is_none());
        assert!(store.parse_slash("/godot-audio help").is_none());
        let commands = store.available_commands();
        assert_eq!(commands.len(), 1);
        assert_eq!(commands[0]["name"], "find-skills");

        store.global.default_skill = Some("godot-audio".into());
        assert!(validate(&store).is_err());
        store.disabled_external.clear();
        refresh_external_from_roots(&mut store, roots);
        assert!(validate(&store).is_ok());
        let block = format_skill_block("skill", store.find("godot-audio").unwrap());
        assert!(block.contains("Skill folder:"));
        assert!(block.contains("Use the references folder."));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn catalog_advertises_only_enabled_skills_without_loading_instructions() {
        let mut store = sample_store();
        store.external = vec![ExternalSkill {
            skill: Skill { name: "external".into(), description: "Useful skill".into(), instructions: "Secret body marker".into(), path: Some("C:/skills/external".into()), branches: vec![] },
            group: String::new(), source: "project".into(), enabled: true,
        }];
        let catalog = store.catalog();
        assert!(catalog.contains("external: Useful skill"));
        assert!(catalog.contains("SKILL.md"));
        assert!(!catalog.contains("Secret body marker"));
        store.external[0].enabled = false;
        assert!(store.catalog().is_empty());
    }

    #[test]
    fn parses_frontmatter_variants() {
        let (name, desc, body) = parse_skill_markdown(
            "---\nname: \"quoted\"\ndescription: |\n  line one\n  line two\nmetadata:\n  foo: bar\n---\nBody\n",
        );
        assert_eq!(name.as_deref(), Some("quoted"));
        assert_eq!(desc.as_deref(), Some("line one\nline two"));
        assert_eq!(body, "Body");
        let (name, desc, body) = parse_skill_markdown("No frontmatter here");
        assert_eq!(name, None);
        assert_eq!(desc, None);
        assert_eq!(body, "No frontmatter here");
    }
}
