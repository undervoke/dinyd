//! Project setup: pin the runtime version and converge agent-host bindings.
//!
//! Version selection and delegation live in `runtime`; lock policy and the
//! `guard` command live in the guard module. This module only resolves which
//! hosts to configure, preflights every managed setting, then writes the pin
//! file and the DinyD-owned entries. It never touches entries it does not own.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufRead, IsTerminal};
use std::path::Path;

use crate::Error;

/// Host slugs accepted by `--hosts` and `guard --host`, in display order.
use crate::guard::HOSTS as HOST_SLUGS;

const HOST_LABELS: [&str; 6] = [
    "Claude Code",
    "Codex Desktop",
    "Cursor Agent",
    "OpenCode",
    "Pi",
    "Kilo Code",
];

/// Marks a plugin file as DinyD-owned. The Kilo template carries it, as did
/// the OpenCode and Pi adapters earlier releases copied into projects.
const MANAGED_MARKER: &str = "dinyd-guard: managed by";
/// npm package whose dependency in the Git root's package.json replaces
/// `.dinyd-version` as the project's version pin. It also carries the
/// OpenCode and Pi adapters that reference hosts load.
pub const NPM_PACKAGE: &str = "@undervoke/dinyd";
/// Launcher line in the Kilo template; init rewrites it per project.
const TEMPLATE_LAUNCHER: &str = r#"const DINYD = ["dinyd"];"#;
const KILO_PLUGIN: &str = ".kilo/plugin/dinyd-guard.ts";

/// How host bindings start the guard: `dinyd` on PATH, or the project's
/// package manager running its installed package.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Launcher {
    Path,
    Pnpm,
    Npm,
}

impl Launcher {
    /// Command words before `guard`.
    fn words(self) -> &'static [&'static str] {
        match self {
            Launcher::Path => &["dinyd"],
            Launcher::Pnpm => &["pnpm", "exec", "dinyd"],
            Launcher::Npm => &["npm", "exec", "--no", "--", "dinyd"],
        }
    }

    fn command(self) -> String {
        self.words().join(" ")
    }
}

/// True when the Git root's package.json depends on [`NPM_PACKAGE`].
pub fn npm_pinned(root: &Path) -> Result<bool, Error> {
    let path = root.join("package.json");
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(Error::Read(format!("package.json: {e}"))),
    };
    let manifest: serde_json::Value =
        serde_json::from_str(&text).map_err(|e| Error::Read(format!("package.json: {e}")))?;
    Ok(["dependencies", "devDependencies"]
        .iter()
        .any(|field| manifest[field].get(NPM_PACKAGE).is_some()))
}

fn launcher(root: &Path) -> Result<Launcher, Error> {
    if !npm_pinned(root)? {
        return Ok(Launcher::Path);
    }
    Ok(if root.join("pnpm-lock.yaml").exists() {
        Launcher::Pnpm
    } else {
        Launcher::Npm
    })
}

/// A hook registration is DinyD-owned when its command starts any
/// launcher's guard, so switching launchers replaces the old entry.
fn is_guard_command(command: &str) -> bool {
    [Launcher::Path, Launcher::Pnpm, Launcher::Npm]
        .iter()
        .any(|launcher| command.starts_with(&format!("{} guard", launcher.command())))
}

const PIN_FILE: &str = ".dinyd-version";

/// Prepare the runtime pin and converge the project's host settings.
///
/// `version` is the exact `--version` the dispatcher already delegated to, or
/// `None` to preserve the existing pin. `hosts` is the raw `--hosts` value,
/// or `None` to keep the existing host set (asking interactively on a TTY).
pub fn init(version: Option<&str>, hosts: Option<&str>) -> Result<(), Error> {
    let cwd = std::env::current_dir().map_err(|e| Error::Read(e.to_string()))?;
    let root = crate::runtime::project_root(&cwd)?;

    let launcher = launcher(&root)?;
    let npm = launcher != Launcher::Path;
    let pinned = if npm {
        None
    } else {
        crate::runtime::read_pin(&root)?.map(|version| version.to_string())
    };
    let selected = select_version(version, pinned.as_deref())?;

    // Preflight before any selection default or write: the selected runtime
    // must be cached, every hook setting and each selected reference host's
    // setting must parse as plain JSON with a structure init understands, and
    // every plugin path must be classifiable without mistaking a read failure
    // for absence.
    let preflight = preflight(&root)?;
    let wanted: BTreeSet<&'static str> = match hosts {
        Some(spec) => parse_hosts(spec)?,
        None if interactive() => prompt_hosts(&preflight)?,
        None => existing_hosts(&preflight),
    };
    refuse_selected(&root, &preflight, &wanted, launcher)?;
    if !npm {
        crate::download::fetch_release(
            &crate::download::parse_version(&selected)?,
            crate::download::build_target(),
        )?;
    }

    let pin_status = converge_pin(&root, npm, pinned.as_deref(), &selected)?;
    let binding = Binding {
        launcher,
        version: &selected,
    };
    let mut report = vec![(PIN_FILE.to_string(), pin_status)];
    report.extend(converge_hosts(&root, &preflight, &wanted, &binding)?);

    println!("dinyd init {selected}");
    for (path, status) in &report {
        println!("{path}: {status}");
    }
    print_next_steps(&wanted, &binding);
    Ok(())
}

/// Refuse a selected host init cannot set up, before anything is written.
fn refuse_selected(
    root: &Path,
    preflight: &Preflight,
    wanted: &BTreeSet<&'static str>,
    launcher: Launcher,
) -> Result<(), Error> {
    if wanted.contains("kilo") && preflight.kilo == PluginState::Unmanaged {
        return Err(Error::Refused(format!(
            "{KILO_PLUGIN}: not managed by dinyd; move it aside before init"
        )));
    }
    if let Some(reason) = wanted
        .iter()
        .find_map(|slug| preflight.settings.get(slug)?.unreadable.clone())
    {
        return Err(Error::Read(reason));
    }
    if launcher != Launcher::Path && wanted.iter().any(|slug| package_list(slug).is_some()) {
        check_installed(root, launcher)?;
    }
    Ok(())
}

/// Under a package.json pin the reference hosts load the installed package,
/// so init must run as that package's runtime. A newer `dinyd` on PATH would
/// otherwise replace working adapters with a reference to an installed
/// release that has none, leaving those hosts unguarded. Delete when init no
/// longer writes a `node_modules` reference.
fn check_installed(root: &Path, launcher: Launcher) -> Result<(), Error> {
    let rel = format!("node_modules/{NPM_PACKAGE}");
    let running = env!("CARGO_PKG_VERSION");
    let installed = std::fs::read_to_string(root.join(&rel).join("package.json"))
        .ok()
        .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
        .and_then(|manifest| manifest["version"].as_str().map(str::to_string));
    let run = launcher.command();
    match installed {
        Some(version) if version == running => Ok(()),
        Some(version) => Err(Error::Refused(format!(
            "{rel} is {version} but this dinyd is {running}; run `{run} init`"
        ))),
        None => Err(Error::Refused(format!(
            "{rel}: not installed; install the project's dependencies, then run `{run} init`"
        ))),
    }
}

/// The version init sets up: the exact `--version` the dispatcher already
/// delegated to, else the existing pin, else the running version.
fn select_version(version: Option<&str>, pinned: Option<&str>) -> Result<String, Error> {
    let running = env!("CARGO_PKG_VERSION");
    match version {
        Some(exact) if exact == running => Ok(running.to_string()),
        Some(exact) => Err(Error::Usage(format!(
            "init --version {exact} reached runtime {running}; the dispatcher must delegate to the selected version before init runs"
        ))),
        None => Ok(pinned.unwrap_or(running).to_string()),
    }
}

/// Converge `.dinyd-version`; returns its report status.
///
/// An explicit selection that matches the pin, and ordinary setup with an
/// existing pin, both leave the file alone: a fresh clone must not acquire
/// an unrelated version change. (Production dispatch already delegated to
/// the pin, so the running version equals it.) Under a package.json pin a
/// leftover file would make dispatch select another runtime, so it goes.
fn converge_pin(
    root: &Path,
    npm: bool,
    pinned: Option<&str>,
    selected: &str,
) -> Result<String, Error> {
    let pin_path = root.join(PIN_FILE);
    if npm {
        return match std::fs::remove_file(&pin_path) {
            Ok(()) => Ok("removed; package.json pins the version".to_string()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                Ok("unused; package.json pins the version".to_string())
            }
            Err(e) => Err(Error::Read(format!("{PIN_FILE}: {e}"))),
        };
    }
    if pinned == Some(selected) {
        return Ok(format!("unchanged {selected}"));
    }
    write_text(&pin_path, &format!("{selected}\n"))?;
    Ok(if pinned.is_none() {
        format!("created {selected}")
    } else {
        format!("updated {selected}")
    })
}

/// Converge every host's binding; returns one report row per path.
fn converge_hosts(
    root: &Path,
    preflight: &Preflight,
    wanted: &BTreeSet<&'static str>,
    binding: &Binding,
) -> Result<Vec<(String, String)>, Error> {
    let mut report = Vec::new();
    for slug in HOST_SLUGS {
        let selected = wanted.contains(slug);
        if slug == "kilo" {
            let status = sync_plugin_host(root, preflight.kilo, selected, binding.launcher)?;
            report.push((KILO_PLUGIN.to_string(), status));
            continue;
        }
        let setting = &preflight.settings[slug];
        let status = sync_setting(root, preflight, slug, selected, binding)?;
        report.push((setting.rel.to_string(), status));
        // The package reference replaces the adapter earlier releases copied.
        if let Some(rel) = setting.legacy {
            std::fs::remove_file(root.join(rel)).map_err(|e| Error::Read(format!("{rel}: {e}")))?;
            report.push((rel.to_string(), "removed".to_string()));
        }
    }
    Ok(report)
}

/// Tell the user what the selected hosts still need before the guard runs.
fn print_next_steps(wanted: &BTreeSet<&'static str>, binding: &Binding) {
    let npm = binding.launcher != Launcher::Path;
    let commands = wanted.iter().any(|slug| package_list(slug).is_none());
    match (npm, commands) {
        (true, true) => println!(
            "Hosts run `{}`; install the project's dependencies in each clone.",
            binding.launcher.command()
        ),
        (true, false) => println!("Install the project's dependencies in each clone."),
        (false, true) => {
            println!(
                "PATH: hosts must resolve `dinyd` on PATH; re-run init after moving the binary."
            )
        }
        (false, false) => {}
    }
    let fetching: Vec<&str> = wanted
        .iter()
        .filter(|slug| package_list(slug).is_some())
        .map(|slug| host_label(slug))
        .collect();
    if !npm && !fetching.is_empty() {
        println!(
            "{}: installs {NPM_PACKAGE}@{} on first start; the guard stays inactive until that install succeeds.",
            fetching.join(", "),
            binding.version
        );
    }
    println!("Hosts read settings when a session starts; open a new session to activate them.");
    if wanted.contains("codex") {
        println!("Codex: trust the project hooks in /hooks before they run.");
    }
}

fn interactive() -> bool {
    std::io::stdin().is_terminal() && std::io::stderr().is_terminal()
}

fn host_label(slug: &str) -> &str {
    HOST_SLUGS
        .iter()
        .position(|s| s == &slug)
        .map(|i| HOST_LABELS[i])
        .unwrap_or(slug)
}

/// Parse a `--hosts` value or an interactive answer into a host set.
fn parse_hosts(spec: &str) -> Result<BTreeSet<&'static str>, Error> {
    let mut set = BTreeSet::new();
    let mut none = false;
    for token in spec.split([',', ' ', '\t', '\n']) {
        let token = token.trim().to_lowercase();
        if token.is_empty() {
            continue;
        }
        if token == "none" {
            none = true;
            continue;
        }
        if token == "orca" {
            return Err(Error::Usage(
                "orca has no binding; choose the host of the agent it launches".to_string(),
            ));
        }
        if let Ok(number) = token.parse::<usize>()
            && (1..=HOST_SLUGS.len()).contains(&number)
        {
            set.insert(HOST_SLUGS[number - 1]);
            continue;
        }
        if HOST_SLUGS.contains(&token.as_str()) {
            let index = HOST_SLUGS
                .iter()
                .position(|s| *s == token.as_str())
                .unwrap();
            set.insert(HOST_SLUGS[index]);
            continue;
        }
        return Err(Error::Usage(format!(
            "unknown host `{token}`; choose from {} or `none`",
            HOST_SLUGS.join(", ")
        )));
    }
    if none && !set.is_empty() {
        return Err(Error::Usage(
            "`none` cannot be combined with host names".to_string(),
        ));
    }
    if none {
        set.clear();
    }
    Ok(set)
}

/// Ask which hosts to configure; existing DinyD registrations are preselected.
fn prompt_hosts(preflight: &Preflight) -> Result<BTreeSet<&'static str>, Error> {
    let defaults = existing_hosts(preflight);
    eprintln!("Configure agent hosts (existing DinyD registrations are preselected):");
    for (index, slug) in HOST_SLUGS.iter().enumerate() {
        let mark = if defaults.contains(slug) { "x" } else { " " };
        eprintln!("  {}) [{mark}] {slug}  {}", index + 1, host_label(slug));
    }
    eprintln!("Enter numbers or slugs separated by commas, `none`, or press Enter to keep.");
    eprint!("hosts> ");
    let mut line = String::new();
    std::io::stdin()
        .lock()
        .read_line(&mut line)
        .map_err(|e| Error::Read(e.to_string()))?;
    if line.trim().is_empty() {
        return Ok(defaults);
    }
    parse_hosts(&line)
}

/// Hosts that already carry a DinyD registration, from preflight state.
fn existing_hosts(preflight: &Preflight) -> BTreeSet<&'static str> {
    let mut set = BTreeSet::new();
    for slug in HOST_SLUGS {
        let owned = if slug == "kilo" {
            preflight.kilo == PluginState::Managed
        } else {
            let setting = &preflight.settings[slug];
            setting.legacy.is_some()
                || setting
                    .value
                    .as_ref()
                    .is_some_and(|value| has_dinyd_registration(slug, value))
        };
        if owned {
            set.insert(slug);
        }
    }
    set
}

/// Settings file for every host except Kilo, relative to the Git root.
fn setting_path(root: &Path, slug: &str) -> &'static str {
    match slug {
        "claude-code" => ".claude/settings.json",
        "codex" => ".codex/hooks.json",
        "cursor" => ".cursor/hooks.json",
        "opencode" => {
            if !root.join(".opencode/opencode.json").exists()
                && root.join(".opencode/opencode.jsonc").exists()
            {
                ".opencode/opencode.jsonc"
            } else {
                ".opencode/opencode.json"
            }
        }
        "pi" => ".pi/settings.json",
        _ => unreachable!("kilo has no settings file"),
    }
}

/// How a reference host lists the npm package in its settings.
struct PackageList {
    /// Settings keys that hold the list. Init writes to the first one the
    /// document already has, else the last.
    keys: &'static [&'static str],
    /// Field naming the package in an object entry.
    field: &'static str,
    /// Prefix of a registry spec.
    scheme: &'static str,
    /// Adapter file earlier releases copied instead.
    legacy: &'static str,
}

impl PackageList {
    fn write_key(&self, document: &serde_json::Map<String, serde_json::Value>) -> &'static str {
        let fallback = self.keys[self.keys.len() - 1];
        self.keys
            .iter()
            .copied()
            .find(|key| document.contains_key(*key))
            .unwrap_or(fallback)
    }
}

/// The package list of a host whose settings name the npm package; `None`
/// for hosts that run a hook command or a generated file.
fn package_list(slug: &str) -> Option<PackageList> {
    match slug {
        "opencode" => Some(PackageList {
            // v2 reads both keys; v1 reads only `plugin` and rejects a
            // document holding `plugins`, which is therefore already v2-only.
            keys: &["plugins", "plugin"],
            field: "package",
            scheme: "",
            legacy: ".opencode/plugins/dinyd-guard.ts",
        }),
        "pi" => Some(PackageList {
            keys: &["packages"],
            field: "source",
            scheme: "npm:",
            legacy: ".pi/extensions/dinyd-guard.ts",
        }),
        _ => None,
    }
}

/// What a selected host's binding runs.
struct Binding<'a> {
    launcher: Launcher,
    version: &'a str,
}

/// The package entry for a reference host. Under a package.json pin it is the
/// installed copy, so the package manager stays the only version source;
/// relative paths resolve from the settings file's directory.
fn package_reference(packages: &PackageList, binding: &Binding) -> String {
    if binding.launcher != Launcher::Path {
        return format!("../node_modules/{NPM_PACKAGE}");
    }
    format!("{}{NPM_PACKAGE}@{}", packages.scheme, binding.version)
}

/// A package entry, bare, as an object, or as an OpenCode v1 `[spec, options]`
/// tuple, is DinyD-owned when it names the package by registry spec or
/// installed path, so a version or launcher change replaces it.
fn is_dinyd_reference(packages: &PackageList, entry: &serde_json::Value) -> bool {
    let named = entry
        .get(packages.field)
        .or_else(|| entry.get(0))
        .unwrap_or(entry);
    let Some(spec) = named.as_str() else {
        return false;
    };
    let spec = spec.strip_prefix(packages.scheme).unwrap_or(spec);
    spec == NPM_PACKAGE
        || spec.starts_with(&format!("{NPM_PACKAGE}@"))
        || spec.ends_with(&format!("/node_modules/{NPM_PACKAGE}"))
}

fn host_event(slug: &str) -> &str {
    match slug {
        "claude-code" | "codex" => "PreToolUse",
        "cursor" => "preToolUse",
        _ => unreachable!("only hook hosts have an event"),
    }
}

fn host_matcher(slug: &str) -> &str {
    match slug {
        "claude-code" => "Edit|Write|MultiEdit",
        "codex" => "apply_patch",
        "cursor" => "Write|Edit|Delete",
        _ => unreachable!("only hook hosts have a matcher"),
    }
}

fn guard_command(slug: &str, launcher: Launcher) -> String {
    format!("{} guard --host {slug}", launcher.command())
}

fn plugin_template(launcher: Launcher) -> String {
    let template = include_str!("../templates/kilo-dinyd-guard.ts");
    let words = serde_json::to_string(launcher.words()).expect("launcher words serialize");
    template.replace(TEMPLATE_LAUNCHER, &format!("const DINYD = {words};"))
}

/// One host's settings file as preflight read it.
struct Setting {
    rel: &'static str,
    value: Option<serde_json::Value>,
    /// The adapter an earlier release copied for this host, still present.
    legacy: Option<&'static str>,
    /// Why init cannot rewrite a reference host's file; an error only when
    /// that host is selected.
    unreadable: Option<String>,
}

struct Preflight {
    /// Settings for every host except Kilo, keyed by slug.
    settings: BTreeMap<&'static str, Setting>,
    kilo: PluginState,
}

/// Read every managed setting and plugin path before writing anything.
fn preflight(root: &Path) -> Result<Preflight, Error> {
    let mut settings = BTreeMap::new();
    for slug in HOST_SLUGS {
        if slug == "kilo" {
            continue;
        }
        let rel = setting_path(root, slug);
        let (value, unreadable) = match preflight_one(root, slug, rel) {
            Ok(value) => (value, None),
            // OpenCode accepts comments and trailing commas, so a file init
            // cannot rewrite is ordinary there and must not block other hosts.
            Err(Error::Read(reason)) if package_list(slug).is_some() => (None, Some(reason)),
            Err(e) => return Err(e),
        };
        let legacy = match package_list(slug) {
            Some(packages) if plugin_state(root, packages.legacy)? == PluginState::Managed => {
                Some(packages.legacy)
            }
            _ => None,
        };
        settings.insert(
            slug,
            Setting {
                rel,
                value,
                legacy,
                unreadable,
            },
        );
    }
    Ok(Preflight {
        settings,
        kilo: plugin_state(root, KILO_PLUGIN)?,
    })
}

fn preflight_one(root: &Path, slug: &str, rel: &str) -> Result<Option<serde_json::Value>, Error> {
    let text = match std::fs::read_to_string(root.join(rel)) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(Error::Read(format!("{rel}: {e}"))),
    };
    if text.trim().is_empty() {
        return Ok(Some(serde_json::Value::Object(Default::default())));
    }
    let value: serde_json::Value = serde_json::from_str(&text).map_err(|_| {
        Error::Read(format!(
            "{rel}: not plain JSON; fix or remove it before init"
        ))
    })?;
    match package_list(slug) {
        Some(packages) => validate_packages(&packages, rel, &value)?,
        None => validate_hooks(rel, &value)?,
    }
    Ok(Some(value))
}

/// Reject a package list init must not rewrite: a non-object document or a
/// non-array list.
fn validate_packages(
    packages: &PackageList,
    rel: &str,
    value: &serde_json::Value,
) -> Result<(), Error> {
    let flawed = |what: &str| Error::Read(format!("{rel}: {what}; fix or remove it before init"));
    let document = value
        .as_object()
        .ok_or_else(|| flawed("not a JSON object"))?;
    for key in packages.keys {
        if document.get(*key).is_some_and(|list| !list.is_array()) {
            return Err(flawed(&format!("`{key}` is not an array")));
        }
    }
    Ok(())
}

/// Reject hook structures init must not rewrite: a non-object document, a
/// non-object `hooks` table, or a non-array event value.
fn validate_hooks(rel: &str, value: &serde_json::Value) -> Result<(), Error> {
    let flawed = |what: &str| Error::Read(format!("{rel}: {what}; fix or remove it before init"));
    let document = value
        .as_object()
        .ok_or_else(|| flawed("not a JSON object"))?;
    let Some(hooks) = document.get("hooks") else {
        return Ok(());
    };
    let table = hooks
        .as_object()
        .ok_or_else(|| flawed("`hooks` is not an object"))?;
    for (event, list) in table {
        let entries = list
            .as_array()
            .ok_or_else(|| flawed(&format!("`hooks.{event}` is not an array")))?;
        for (index, entry) in entries.iter().enumerate() {
            let malformed = entry
                .as_object()
                .is_some_and(|group| group.get("hooks").is_some_and(|hooks| !hooks.is_array()));
            if malformed {
                return Err(flawed(&format!(
                    "`hooks.{event}[{index}].hooks` is not an array"
                )));
            }
        }
    }
    Ok(())
}

/// Plugin path state, classified before any write so a read failure never
/// looks like absence.
#[derive(Clone, Copy, PartialEq, Eq)]
enum PluginState {
    Absent,
    Managed,
    Unmanaged,
}

fn plugin_state(root: &Path, rel: &str) -> Result<PluginState, Error> {
    match std::fs::read_to_string(root.join(rel)) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(PluginState::Absent),
        Err(e) => Err(Error::Read(format!("{rel}: {e}"))),
        Ok(text) if text.contains(MANAGED_MARKER) => Ok(PluginState::Managed),
        Ok(_) => Ok(PluginState::Unmanaged),
    }
}

fn hook_lists(value: &serde_json::Value) -> Vec<&Vec<serde_json::Value>> {
    let mut lists = Vec::new();
    if let Some(hooks) = value.get("hooks").and_then(|h| h.as_object()) {
        for list in hooks.values() {
            if let Some(list) = list.as_array() {
                lists.push(list);
            }
        }
    }
    lists
}

/// Remove DinyD-owned hooks at any depth, preserving sibling entries.
fn strip_dinyd(entry: &mut serde_json::Value) {
    if let Some(inner) = entry.get_mut("hooks").and_then(|h| h.as_array_mut()) {
        for hook in inner.iter_mut() {
            strip_dinyd(hook);
        }
        inner.retain(|hook| !entry_is_dinyd(hook));
    }
}

fn entry_is_dinyd(entry: &serde_json::Value) -> bool {
    if entry
        .get("command")
        .and_then(|command| command.as_str())
        .is_some_and(is_guard_command)
    {
        return true;
    }
    if let Some(hooks) = entry.get("hooks").and_then(|h| h.as_array()) {
        return hooks.iter().any(entry_is_dinyd);
    }
    false
}

fn has_dinyd_registration(slug: &str, value: &serde_json::Value) -> bool {
    if let Some(packages) = package_list(slug) {
        return packages
            .keys
            .iter()
            .filter_map(|key| value.get(*key).and_then(|list| list.as_array()))
            .flatten()
            .any(|entry| is_dinyd_reference(&packages, entry));
    }
    hook_lists(value)
        .iter()
        .any(|list| list.iter().any(entry_is_dinyd))
}

/// Merge the desired package reference into a reference host's settings.
/// Returns the value to write, or `None` when the file should not exist.
/// The reference keeps the position of the entry it replaces in its list.
fn merged_reference(
    packages: &PackageList,
    current: Option<&serde_json::Value>,
    reference: Option<&str>,
) -> Option<serde_json::Value> {
    let mut root = current
        .cloned()
        .unwrap_or_else(|| serde_json::Value::Object(Default::default()));
    let map = root
        .as_object_mut()
        .expect("preflight validated the document");
    let target = packages.write_key(map);
    let slot = map
        .get(target)
        .and_then(|list| list.as_array())
        .and_then(|list| {
            list.iter()
                .position(|entry| is_dinyd_reference(packages, entry))
        });
    for &key in packages.keys {
        let emptied = map
            .get_mut(key)
            .is_some_and(|list| strip_references(packages, list));
        // Prune only a list init emptied and does not refill.
        if emptied && (key != target || reference.is_none()) {
            map.shift_remove(key);
        }
    }
    if let Some(reference) = reference {
        let list = map
            .entry(target)
            .or_insert_with(|| serde_json::Value::Array(Vec::new()))
            .as_array_mut()
            .expect("preflight validated the package list");
        list.insert(
            slot.unwrap_or(list.len()),
            serde_json::Value::from(reference),
        );
    }
    if map.is_empty() { None } else { Some(root) }
}

/// Remove DinyD-owned entries from a package list; returns whether that
/// emptied it.
fn strip_references(packages: &PackageList, list: &mut serde_json::Value) -> bool {
    let list = list
        .as_array_mut()
        .expect("preflight validated the package list");
    let before = list.len();
    list.retain(|entry| !is_dinyd_reference(packages, entry));
    list.len() < before && list.is_empty()
}

/// The canonical hook entry for a selected host.
fn canonical_entry(slug: &str, launcher: Launcher) -> serde_json::Value {
    let command = guard_command(slug, launcher);
    match slug {
        "cursor" => serde_json::json!({
            "command": command,
            "matcher": host_matcher(slug),
            "failClosed": true,
        }),
        _ => serde_json::json!({
            "matcher": host_matcher(slug),
            "hooks": [{"type": "command", "command": command}],
        }),
    }
}

fn canonical_hook(slug: &str, launcher: Launcher) -> serde_json::Value {
    serde_json::json!({"type": "command", "command": guard_command(slug, launcher)})
}

/// Merge the desired host state into its JSON value. Returns the value to
/// write, or `None` when the file should not exist. Shapes are preflighted;
/// anything unexpected is left exactly as it was.
fn merged_json(
    slug: &str,
    current: Option<&serde_json::Value>,
    selected: bool,
    launcher: Launcher,
) -> Option<serde_json::Value> {
    let mut root = current
        .cloned()
        .unwrap_or_else(|| serde_json::Value::Object(Default::default()));
    let map = root.as_object_mut()?;
    let hooks_value = map.shift_remove("hooks");
    let mut hooks = match hooks_value {
        None => Default::default(),
        Some(serde_json::Value::Object(table)) => table,
        Some(other) => {
            map.insert("hooks".to_string(), other);
            return Some(root);
        }
    };

    // Strip every DinyD-owned entry; unrelated entries are preserved as-is.
    // Nested matcher groups lose only their DinyD hooks, so a group that also
    // runs another tool keeps running it. Only events init stripped from are
    // ever pruned; unrelated empty groups stay untouched.
    let mut stripped = BTreeSet::new();
    for (event, list) in hooks.iter_mut() {
        let Some(list) = list.as_array_mut() else {
            continue;
        };
        let before = list.len();
        let owned: Vec<bool> = list.iter().map(entry_is_dinyd).collect();
        for entry in list.iter_mut() {
            strip_dinyd(entry);
        }
        let mut drop: Vec<usize> = Vec::new();
        for (index, entry) in list.iter().enumerate() {
            match entry.get("hooks").and_then(|h| h.as_array()) {
                Some(inner) if inner.is_empty() => {
                    let shell_only = entry
                        .as_object()
                        .is_some_and(|map| map.keys().all(|k| k == "matcher" || k == "hooks"));
                    if shell_only && owned[index] {
                        drop.push(index);
                    }
                }
                Some(_) => {}
                None if entry_is_dinyd(entry) => drop.push(index),
                None => {}
            }
        }
        for index in drop.into_iter().rev() {
            list.remove(index);
        }
        if list.len() != before {
            stripped.insert(event.clone());
        }
    }
    if selected {
        let event = host_event(slug);
        let entry = hooks
            .entry(event.to_string())
            .or_insert_with(|| serde_json::Value::Array(Vec::new()));
        let Some(list) = entry.as_array_mut() else {
            // Preflight rejects this shape; leave the file as it was.
            if !hooks.is_empty() {
                map.insert("hooks".to_string(), serde_json::Value::Object(hooks));
            }
            return Some(root);
        };
        if slug == "cursor" {
            list.push(canonical_entry(slug, launcher));
        } else {
            match list
                .iter_mut()
                .find(|e| e.get("matcher").and_then(|m| m.as_str()) == Some(host_matcher(slug)))
            {
                Some(group) => {
                    let map = match group.as_object_mut() {
                        Some(map) => map,
                        // Preflight cannot see this shape; leave the file as it was.
                        None => {
                            if !hooks.is_empty() {
                                map.insert("hooks".to_string(), serde_json::Value::Object(hooks));
                            }
                            return Some(root);
                        }
                    };
                    if !map.get("hooks").is_some_and(|h| h.is_array()) {
                        map.insert("hooks".to_string(), serde_json::Value::Array(Vec::new()));
                    }
                    map.get_mut("hooks")
                        .and_then(|h| h.as_array_mut())
                        .unwrap()
                        .push(canonical_hook(slug, launcher));
                }
                None => list.push(canonical_entry(slug, launcher)),
            }
        }
    }
    if selected && slug == "cursor" {
        // The host schema versions the file; keep an existing version, add
        // the current one when the file did not name any.
        map.entry("version".to_string())
            .or_insert(serde_json::Value::from(1));
    }
    hooks.retain(|event, list| {
        !stripped.contains(event) || list.as_array().is_none_or(|l| !l.is_empty())
    });
    if !hooks.is_empty() {
        map.insert("hooks".to_string(), serde_json::Value::Object(hooks));
    }

    if map.is_empty() { None } else { Some(root) }
}

fn write_text(path: &Path, text: &str) -> Result<(), Error> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)
            .map_err(|e| Error::Read(format!("{}: {e}", path.display())))?;
    }
    std::fs::write(path, text).map_err(|e| Error::Read(format!("{}: {e}", path.display())))
}

fn render_json(value: &serde_json::Value) -> String {
    let mut text = serde_json::to_string_pretty(value).unwrap_or_else(|_| "{}".to_string());
    text.push('\n');
    text
}

/// Converge one host settings file; returns its report status.
fn sync_setting(
    root: &Path,
    preflight: &Preflight,
    slug: &str,
    selected: bool,
    binding: &Binding,
) -> Result<String, Error> {
    let setting = &preflight.settings[slug];
    if setting.unreadable.is_some() {
        return Ok("skipped; init cannot rewrite it".to_string());
    }
    let current = setting.value.as_ref();
    if !selected && !current.is_some_and(|value| has_dinyd_registration(slug, value)) {
        return Ok("unchanged".to_string());
    }
    let merged = match package_list(slug) {
        Some(packages) => {
            let reference = selected.then(|| package_reference(&packages, binding));
            merged_reference(&packages, current, reference.as_deref())
        }
        None => merged_json(slug, current, selected, binding.launcher),
    };
    write_setting(root, setting.rel, merged)
}

/// Write a merged setting, or remove the file when `merged` is `None`;
/// returns its report status.
fn write_setting(
    root: &Path,
    rel: &str,
    merged: Option<serde_json::Value>,
) -> Result<String, Error> {
    let path = root.join(rel);
    let had_file = std::fs::symlink_metadata(&path).is_ok();
    match (had_file, merged) {
        (false, None) => Ok("unchanged".to_string()),
        (true, None) => {
            std::fs::remove_file(&path).map_err(|e| Error::Read(format!("{rel}: {e}")))?;
            Ok("removed".to_string())
        }
        (_, Some(value)) => {
            let text = render_json(&value);
            let unchanged = had_file
                && std::fs::read_to_string(&path)
                    .map(|old| old == text)
                    .unwrap_or(false);
            if unchanged {
                return Ok("unchanged".to_string());
            }
            let created = !had_file;
            write_text(&path, &text)?;
            Ok(if created {
                "created".to_string()
            } else {
                "updated".to_string()
            })
        }
    }
}

/// Converge Kilo's adapter file from preflight state; returns its report
/// status. An unmanaged file at the DinyD path is refused in preflight, so a
/// selected host here is always absent or managed.
fn sync_plugin_host(
    root: &Path,
    state: PluginState,
    selected: bool,
    launcher: Launcher,
) -> Result<String, Error> {
    let rel = KILO_PLUGIN;
    let path = root.join(rel);
    match (selected, state) {
        (false, PluginState::Managed) => {
            std::fs::remove_file(&path).map_err(|e| Error::Read(format!("{rel}: {e}")))?;
            Ok("removed".to_string())
        }
        (false, _) => Ok("unchanged".to_string()),
        (true, PluginState::Absent) => {
            write_text(&path, &plugin_template(launcher))?;
            Ok("created".to_string())
        }
        (true, PluginState::Managed) => {
            let template = plugin_template(launcher);
            let current =
                std::fs::read_to_string(&path).map_err(|e| Error::Read(format!("{rel}: {e}")))?;
            if current == template {
                Ok("unchanged".to_string())
            } else {
                write_text(&path, &template)?;
                Ok("updated".to_string())
            }
        }
        (true, PluginState::Unmanaged) => {
            unreachable!("unmanaged selected plugin is refused in preflight")
        }
    }
}
