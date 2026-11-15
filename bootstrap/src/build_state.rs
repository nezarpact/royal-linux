use crate::build::{BuildRecipe, BuildType};
use crate::config::Config;
use crate::source::SourceDefinition;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Current manifest schema version. Increment on breaking changes.
pub const MANIFEST_SCHEMA_VERSION: u32 = 1;

/// Manifest file extension.
const MANIFEST_EXT: &str = ".toml";

/// Temporary manifest file prefix.
const MANIFEST_TMP_PREFIX: &str = ".";

/// Build state cache validation result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CacheStatus {
    /// Cache is valid, package can be reused.
    Valid,
    /// Cache is invalid for the given reason.
    Invalid(String),
    /// No manifest found for this package.
    Missing,
    /// Manifest exists but is corrupted/unreadable.
    Corrupt(String),
}

impl CacheStatus {
    /// Returns true if the cache is valid and package can be skipped.
    pub fn is_valid(&self) -> bool {
        matches!(self, CacheStatus::Valid)
    }

    /// Returns a human-readable reason for cache invalidation (or "valid").
    pub fn reason(&self) -> String {
        match self {
            CacheStatus::Valid => "valid".to_string(),
            CacheStatus::Invalid(reason) => reason.clone(),
            CacheStatus::Missing => "no build state manifest found".to_string(),
            CacheStatus::Corrupt(reason) => format!("corrupt manifest: {}", reason),
        }
    }
}

/// Package identity in manifest.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PackageInfo {
    pub name: String,
    pub version: String,
}

/// All fingerprints needed for cache validation.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Fingerprints {
    /// Hash of recipe fields affecting build output.
    pub recipe: String,
    /// Source fingerprint (name-version-sha256).
    pub source: String,
    /// Hash of relevant build config (opt_level, cflags, cxxflags, ldflags).
    pub build_config: String,
    /// Hash of target triplet.
    pub target_config: String,
    /// Dependency name -> dependency recipe fingerprint.
    #[serde(default)]
    pub dependencies: HashMap<String, String>,
}

/// Installed file entry in manifest.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct InstalledFile {
    /// Path relative to sysroot.
    pub path: String,
    /// SHA-256 hash of file content (empty for symlinks/directories).
    #[serde(default)]
    pub hash: String,
    /// File type: "file", "symlink", or "directory".
    #[serde(rename = "type")]
    pub file_type: String,
    /// Symlink target (relative path within sysroot).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub target: String,
}

/// Manifest metadata.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ManifestMetadata {
    /// Build start timestamp (RFC3339).
    pub built_at: String,
    /// Publication completion timestamp (RFC3339).
    pub published_at: String,
    /// Build duration in milliseconds.
    pub build_duration_ms: u64,
    /// Path to build log file.
    pub log_path: String,
}

/// Complete build state manifest.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BuildManifest {
    /// Manifest schema version.
    pub schema_version: u32,
    /// Package identity.
    pub package: PackageInfo,
    /// Input fingerprints.
    pub fingerprints: Fingerprints,
    /// Installed file inventory.
    #[serde(default)]
    pub files: Vec<InstalledFile>,
    /// Build metadata.
    pub metadata: ManifestMetadata,
}

impl BuildManifest {
    /// Validates that a package name or version doesn't contain path traversal components.
    fn validate_package_ident(name: &str, version: &str) -> Result<(), String> {
        for (field_name, value) in [("name", name), ("version", version)] {
            if value.contains('/') || value.contains('\\') || value.contains("..") {
                return Err(format!("invalid {}: contains path traversal components", field_name));
            }
            if value.is_empty() {
                return Err(format!("invalid {}: cannot be empty", field_name));
            }
        }
        Ok(())
    }

    /// Returns the manifest file path for a package.
    pub fn manifest_path(state_dir: &Path, name: &str, version: &str) -> Result<PathBuf, String> {
        Self::validate_package_ident(name, version)?;
        Ok(state_dir.join(format!("{}-{}{}", name, version, MANIFEST_EXT)))
    }

    /// Returns the temporary manifest file path for atomic writes.
    pub fn temp_manifest_path(state_dir: &Path, name: &str, version: &str) -> Result<PathBuf, String> {
        Self::validate_package_ident(name, version)?;
        Ok(state_dir.join(format!(
            "{}{}-{}-{}{}",
            MANIFEST_TMP_PREFIX,
            name,
            version,
            std::process::id(),
            MANIFEST_EXT
        )))
    }

    /// Loads a manifest from disk.
    pub fn load(state_dir: &Path, name: &str, version: &str) -> Result<Self, String> {
        let path = Self::manifest_path(state_dir, name, version)?;
        if !path.exists() {
            return Err("manifest not found".to_string());
        }
        let content = fs::read_to_string(&path).map_err(|e| format!("failed to read manifest: {}", e))?;
        let manifest: BuildManifest = toml::from_str(&content).map_err(|e| format!("failed to parse manifest: {}", e))?;
        Ok(manifest)
    }

    /// Atomically writes the manifest to disk.
    pub fn save(&self, state_dir: &Path) -> Result<(), String> {
        fs::create_dir_all(state_dir).map_err(|e| format!("failed to create state directory: {}", e))?;

        let manifest_path = Self::manifest_path(state_dir, &self.package.name, &self.package.version)?;
        let temp_path = Self::temp_manifest_path(state_dir, &self.package.name, &self.package.version)?;

        let content = toml::to_string_pretty(self).map_err(|e| format!("failed to serialize manifest: {}", e))?;
        fs::write(&temp_path, content).map_err(|e| format!("failed to write temp manifest: {}", e))?;
        fs::rename(&temp_path, &manifest_path).map_err(|e| format!("failed to rename manifest: {}", e))?;

        Ok(())
    }

    /// Removes the manifest file (for invalidation).
    pub fn remove(state_dir: &Path, name: &str, version: &str) -> Result<(), String> {
        let path = Self::manifest_path(state_dir, name, version)?;
        if path.exists() {
            fs::remove_file(&path).map_err(|e| format!("failed to remove manifest: {}", e))?;
        }
        Ok(())
    }

    /// Validates the manifest against current recipe, source, and config.
    pub fn validate(&self, recipe: &BuildRecipe, source_def: &SourceDefinition, config: &Config) -> CacheStatus {
        // 1. Schema version
        if self.schema_version != MANIFEST_SCHEMA_VERSION {
            return CacheStatus::Invalid(format!(
                "schema version mismatch: expected {}, got {}",
                MANIFEST_SCHEMA_VERSION, self.schema_version
            ));
        }

        // 2. Package identity
        if self.package.name != recipe.name || self.package.version != recipe.version {
            return CacheStatus::Invalid("package identity mismatch".to_string());
        }

        // 3. Recipe fingerprint
        let expected_recipe_fp = compute_recipe_fingerprint(recipe);
        if self.fingerprints.recipe != expected_recipe_fp {
            return CacheStatus::Invalid("recipe changed".to_string());
        }

        // 4. Source fingerprint
        let expected_source_fp = source_def.cache_key();
        if self.fingerprints.source != expected_source_fp {
            return CacheStatus::Invalid("source changed".to_string());
        }

        // 5. Build config fingerprint
        let expected_build_fp = compute_build_config_fingerprint(&config.build);
        if self.fingerprints.build_config != expected_build_fp {
            return CacheStatus::Invalid("build config changed".to_string());
        }

        // 6. Target config fingerprint
        let expected_target_fp = compute_target_config_fingerprint(&config.target);
        if self.fingerprints.target_config != expected_target_fp {
            return CacheStatus::Invalid("target config changed".to_string());
        }

        // 7. Dependency fingerprints
        for dep_name in &recipe.depends {
            let expected_dep_fp = self.fingerprints.dependencies.get(dep_name);
            if expected_dep_fp.is_none() {
                return CacheStatus::Invalid(format!("dependency {} missing from manifest", dep_name));
            }
        }

        // 8. Installed files verification
        let sysroot = &config.directories.sysroot;
        for file in &self.files {
            let sysroot_path = sysroot.join(&file.path);
            if !sysroot_path.exists() {
                return CacheStatus::Invalid(format!("installed file missing: {}", file.path));
            }

            match file.file_type.as_str() {
                "file" => {
                    if !file.hash.is_empty() {
                        let actual_hash = match compute_file_hash(&sysroot_path) {
                            Ok(h) => h,
                            Err(e) => return CacheStatus::Invalid(format!("failed to hash {}: {}", file.path, e)),
                        };
                        if actual_hash != file.hash {
                            return CacheStatus::Invalid(format!("installed file modified: {}", file.path));
                        }
                    }
                }
                "symlink" => {
                    let target = match fs::read_link(&sysroot_path) {
                        Ok(t) => t,
                        Err(e) => return CacheStatus::Invalid(format!("failed to read symlink {}: {}", file.path, e)),
                    };
                    let expected_target = PathBuf::from(&file.target);
                    if target != expected_target {
                        return CacheStatus::Invalid(format!("symlink target changed: {} -> {} (expected {})", file.path, target.display(), file.target));
                    }
                }
                "directory" => {
                    if !sysroot_path.is_dir() {
                        return CacheStatus::Invalid(format!("expected directory, found file: {}", file.path));
                    }
                }
                _ => {
                    return CacheStatus::Invalid(format!("unknown file type '{}' for {}", file.file_type, file.path));
                }
            }
        }

        CacheStatus::Valid
    }
}

/// Computes a SHA-256 hash of the input string, returning lowercase hex.
fn hash_string(input: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(input.as_bytes());
    format!("{:x}", hasher.finalize())
}

/// Computes a SHA-256 hash of a file's contents.
fn compute_file_hash(path: &Path) -> Result<String, std::io::Error> {
    let mut hasher = Sha256::new();
    let mut file = fs::File::open(path)?;
    std::io::copy(&mut file, &mut hasher)?;
    Ok(format!("{:x}", hasher.finalize()))
}

/// Computes the recipe fingerprint from fields that affect build output.
fn compute_recipe_fingerprint(recipe: &BuildRecipe) -> String {
    // Create a canonical representation of the recipe
    let mut parts = vec![
        recipe.name.clone(),
        recipe.version.clone(),
        recipe.source.clone(),
        recipe.depends.join(","),
    ];
    // BuildType doesn't implement Display, use match
    let build_type_str = match recipe.build_type {
        BuildType::InTree => "in_tree",
        BuildType::OutOfTree => "out_of_tree",
    };
    parts.push(build_type_str.to_string());

    // Build steps
    for step in &recipe.build {
        parts.push(step.command.clone());
        parts.push(step.args.join(" "));
        parts.push(step.workdir.clone().unwrap_or_default());
        parts.push(step.env.iter().map(|(k, v)| format!("{}={}", k, v)).collect::<Vec<_>>().join(";"));
    }

    // Install steps
    for step in &recipe.install {
        parts.push(step.command.clone());
        parts.push(step.args.join(" "));
        parts.push(step.workdir.clone().unwrap_or_default());
        parts.push(step.env.iter().map(|(k, v)| format!("{}={}", k, v)).collect::<Vec<_>>().join(";"));
    }

    // Recipe-level env
    parts.push(recipe.env.iter().map(|(k, v)| format!("{}={}", k, v)).collect::<Vec<_>>().join(";"));
    parts.push(recipe.workdir.clone().unwrap_or_default());

    hash_string(&parts.join("|"))
}

/// Computes the build config fingerprint from relevant fields.
fn compute_build_config_fingerprint(build_config: &crate::config::BuildConfig) -> String {
    let parts = [
        build_config.opt_level.clone(),
        build_config.cflags.join(" "),
        build_config.cxxflags.join(" "),
        build_config.ldflags.join(" "),
    ];
    // Exclude: jobs, verbose, keep_on_failure (don't affect output)
    hash_string(&parts.join("|"))
}

/// Computes the target config fingerprint.
fn compute_target_config_fingerprint(target_config: &crate::config::TargetConfig) -> String {
    hash_string(&target_config.triplet())
}

/// Computes dependency fingerprints from current manifests.
pub fn compute_dependency_fingerprints(
    recipe: &BuildRecipe,
    _state_dir: &Path,
) -> Result<HashMap<String, String>, String> {
    let mut deps = HashMap::new();
    for dep_name in &recipe.depends {
        // Try to load dependency's manifest to get its recipe fingerprint
        // We need to find the version - for now, we'll need to look it up from recipes
        // This is a limitation - we'd need the dep's version
        // For now, we'll compute a composite fingerprint
        // In practice, this should be called with the full recipe map
        deps.insert(dep_name.clone(), "placeholder".to_string());
    }
    Ok(deps)
}

/// Computes dependency fingerprints given all recipes.
pub fn compute_dependency_fingerprints_with_recipes(
    recipe: &BuildRecipe,
    all_recipes: &HashMap<String, BuildRecipe>,
    state_dir: &Path,
) -> Result<HashMap<String, String>, String> {
    let mut deps = HashMap::new();
    for dep_name in &recipe.depends {
        if let Some(dep_recipe) = all_recipes.get(dep_name) {
            // Try to load dep's manifest first
            if let Ok(manifest) = BuildManifest::load(state_dir, dep_name, &dep_recipe.version) {
                deps.insert(dep_name.clone(), manifest.fingerprints.recipe);
            } else {
                // No manifest - compute expected fingerprint from current recipe
                deps.insert(dep_name.clone(), compute_recipe_fingerprint(dep_recipe));
            }
        } else {
            return Err(format!("dependency '{}' not found in recipes", dep_name));
        }
    }
    Ok(deps)
}

/// Creates a BuildManifest after successful build and publication.
pub fn create_manifest(
    recipe: &BuildRecipe,
    source_def: &SourceDefinition,
    config: &Config,
    staging_dir: &Path,
    build_duration: Duration,
    log_path: &Path,
    all_recipes: &HashMap<String, BuildRecipe>,
) -> Result<BuildManifest, String> {
    // Inventory staging directory (which mirrors what was published to sysroot)
    let files = inventory_staging_dir(staging_dir)?;

    // Compute all fingerprints
    let fingerprints = Fingerprints {
        recipe: compute_recipe_fingerprint(recipe),
        source: source_def.cache_key(),
        build_config: compute_build_config_fingerprint(&config.build),
        target_config: compute_target_config_fingerprint(&config.target),
        dependencies: compute_dependency_fingerprints_with_recipes(recipe, all_recipes, &config.directories.workspace.join("state"))?,
    };

    let now = chrono::Local::now().to_rfc3339();

    Ok(BuildManifest {
        schema_version: MANIFEST_SCHEMA_VERSION,
        package: PackageInfo {
            name: recipe.name.clone(),
            version: recipe.version.clone(),
        },
        fingerprints,
        files,
        metadata: ManifestMetadata {
            built_at: now.clone(),
            published_at: now,
            build_duration_ms: build_duration.as_millis() as u64,
            log_path: log_path.display().to_string(),
        },
    })
}

/// Inventories all files in the staging directory.
fn inventory_staging_dir(staging_dir: &Path) -> Result<Vec<InstalledFile>, String> {
    let mut files = Vec::new();
    inventory_dir_recursive(staging_dir, staging_dir, &mut files)?;
    // Sort for deterministic output
    files.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(files)
}

/// Recursively inventories a directory.
fn inventory_dir_recursive(
    root: &Path,
    current: &Path,
    files: &mut Vec<InstalledFile>,
) -> Result<(), String> {
    let entries = fs::read_dir(current).map_err(|e| format!("failed to read directory: {}", e))?;
    for entry in entries {
        let entry = entry.map_err(|e| format!("failed to read dir entry: {}", e))?;
        let path = entry.path();
        let file_type = entry.file_type().map_err(|e| format!("failed to get file type: {}", e))?;

        // Get relative path from staging root
        let rel_path = path.strip_prefix(root).map_err(|e| format!("failed to strip prefix: {}", e))?;
        let rel_str = rel_path.to_string_lossy().to_string();

        if file_type.is_dir() {
            files.push(InstalledFile {
                path: rel_str,
                hash: String::new(),
                file_type: "directory".to_string(),
                target: String::new(),
            });
            inventory_dir_recursive(root, &path, files)?;
        } else if file_type.is_symlink() {
            let target = fs::read_link(&path).map_err(|e| format!("failed to read symlink: {}", e))?;
            files.push(InstalledFile {
                path: rel_str,
                hash: String::new(),
                file_type: "symlink".to_string(),
                target: target.to_string_lossy().to_string(),
            });
        } else if file_type.is_file() {
            let hash = compute_file_hash(&path).map_err(|e| format!("failed to hash file: {}", e))?;
            files.push(InstalledFile {
                path: rel_str,
                hash,
                file_type: "file".to_string(),
                target: String::new(),
            });
        }
        // Skip other file types (sockets, devices, etc.)
    }
    Ok(())
}

/// Checks if a package has a valid cache.
pub fn check_cache(
    name: &str,
    version: &str,
    recipe: &BuildRecipe,
    source_def: &SourceDefinition,
    config: &Config,
) -> CacheStatus {
    let state_dir = &config.directories.workspace.join("state");
    match BuildManifest::load(state_dir, name, version) {
        Ok(manifest) => manifest.validate(recipe, source_def, config),
        Err(e) if e.contains("not found") => CacheStatus::Missing,
        Err(e) => CacheStatus::Corrupt(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::build::{BuildRecipe, BuildStep, BuildType};
    use crate::config::{Architecture, BuildConfig, Config, DirectoryConfig, TargetConfig};
    use std::collections::HashMap;
    use tempfile::tempdir;

    fn create_test_recipe(name: &str, version: &str) -> BuildRecipe {
        BuildRecipe {
            name: name.to_string(),
            version: version.to_string(),
            source: format!("src-{}", name),
            depends: vec![],
            build: vec![BuildStep {
                command: "true".to_string(),
                args: vec![],
                workdir: None,
                env: HashMap::new(),
                description: None,
                continue_on_failure: false,
            }],
            install: vec![],
            env: HashMap::new(),
            workdir: None,
            build_type: BuildType::InTree,
        }
    }

    fn create_test_source_def(name: &str, version: &str) -> SourceDefinition {
        SourceDefinition {
            name: name.to_string(),
            version: version.to_string(),
            url: format!("https://example.com/{}-{}.tar.gz", name, version),
            sha256: "abcdef1234567890abcdef1234567890abcdef1234567890abcdef1234567890".to_string(),
            archive: format!("{}-{}.tar.gz", name, version),
        }
    }

    fn create_test_config() -> Config {
        let temp_dir = tempdir().unwrap();
        let workspace = temp_dir.path().join("workspace");
        Config {
            host: Default::default(),
            target: TargetConfig {
                arch: Architecture::X86_64,
                vendor: "unknown".to_string(),
                os: "linux".to_string(),
                abi: "gnu".to_string(),
            },
            directories: DirectoryConfig {
                workspace: workspace.clone(),
                source: workspace.join("sources"),
                build: workspace.join("build"),
                output: workspace.join("output"),
                toolchain: workspace.join("toolchain"),
                sysroot: workspace.join("sysroot"),
                logs: workspace.join("logs"),
                staging: workspace.join("staging"),
                state: workspace.join("state"),
            },
            build: BuildConfig::default(),
        }
    }

    #[test]
    fn test_recipe_fingerprint_stable() {
        let recipe = create_test_recipe("test-pkg", "1.0");
        let fp1 = compute_recipe_fingerprint(&recipe);
        let fp2 = compute_recipe_fingerprint(&recipe);
        assert_eq!(fp1, fp2);
    }

    #[test]
    fn test_recipe_fingerprint_changes_with_deps() {
        let mut recipe1 = create_test_recipe("test-pkg", "1.0");
        let fp1 = compute_recipe_fingerprint(&recipe1);

        recipe1.depends = vec!["dep1".to_string()];
        let fp2 = compute_recipe_fingerprint(&recipe1);

        assert_ne!(fp1, fp2);
    }

    #[test]
    fn test_build_config_fingerprint_excludes_irrelevant() {
        let mut config1 = BuildConfig::default();
        config1.jobs = Some(4);
        config1.verbose = true;
        config1.keep_on_failure = true;

        let mut config2 = BuildConfig::default();
        config2.jobs = Some(8);
        config2.verbose = false;
        config2.keep_on_failure = false;

        let fp1 = compute_build_config_fingerprint(&config1);
        let fp2 = compute_build_config_fingerprint(&config2);

        // Should be equal since only irrelevant fields differ
        assert_eq!(fp1, fp2);
    }

    #[test]
    fn test_build_config_fingerprint_changes_with_relevant() {
        let mut config1 = BuildConfig::default();
        config1.opt_level = "3".to_string();

        let mut config2 = BuildConfig::default();
        config2.opt_level = "2".to_string();

        let fp1 = compute_build_config_fingerprint(&config1);
        let fp2 = compute_build_config_fingerprint(&config2);

        assert_ne!(fp1, fp2);
    }

    #[test]
    fn test_target_config_fingerprint() {
        let target1 = TargetConfig {
            arch: Architecture::X86_64,
            vendor: "unknown".to_string(),
            os: "linux".to_string(),
            abi: "gnu".to_string(),
        };
        let target2 = TargetConfig {
            arch: Architecture::Aarch64,
            vendor: "unknown".to_string(),
            os: "linux".to_string(),
            abi: "gnu".to_string(),
        };

        let fp1 = compute_target_config_fingerprint(&target1);
        let fp2 = compute_target_config_fingerprint(&target2);

        assert_ne!(fp1, fp2);
    }

    #[test]
    fn test_manifest_serialization() {
        let temp_dir = tempdir().unwrap();
        let state_dir = temp_dir.path().join("state");
        fs::create_dir_all(&state_dir).unwrap();

        let config = create_test_config();
        let recipe = create_test_recipe("test-pkg", "1.0");
        let source_def = create_test_source_def("test-pkg", "1.0");

        // Create a dummy staging dir with a file
        let staging_dir = temp_dir.path().join("staging");
        fs::create_dir_all(&staging_dir.join("usr/lib")).unwrap();
        fs::write(&staging_dir.join("usr/lib/libtest.so"), b"test content").unwrap();

        // Also populate sysroot (simulating publication)
        fs::create_dir_all(&config.directories.sysroot.join("usr/lib")).unwrap();
        fs::write(&config.directories.sysroot.join("usr/lib/libtest.so"), b"test content").unwrap();

        let mut recipes = HashMap::new();
        recipes.insert("test-pkg".to_string(), recipe.clone());

        let manifest = create_manifest(
            &recipe,
            &source_def,
            &config,
            &staging_dir,
            Duration::from_secs(10),
            &PathBuf::from("logs/test-pkg-1.0.log"),
            &recipes,
        ).unwrap();

        // Save and reload
        manifest.save(&state_dir).unwrap();

        let loaded = BuildManifest::load(&state_dir, "test-pkg", "1.0").unwrap();
        assert_eq!(manifest, loaded);

        // Validate
        let status = loaded.validate(&recipe, &source_def, &config);
        assert!(status.is_valid());
    }

    #[test]
    fn test_manifest_invalidates_on_recipe_change() {
        let temp_dir = tempdir().unwrap();
        let state_dir = temp_dir.path().join("state");
        fs::create_dir_all(&state_dir).unwrap();

        let config = create_test_config();
        let recipe = create_test_recipe("test-pkg", "1.0");
        let source_def = create_test_source_def("test-pkg", "1.0");

        let staging_dir = temp_dir.path().join("staging");
        fs::create_dir_all(&staging_dir.join("usr/lib")).unwrap();
        fs::write(&staging_dir.join("usr/lib/libtest.so"), b"test content").unwrap();

        // Also populate sysroot (simulating publication)
        fs::create_dir_all(&config.directories.sysroot.join("usr/lib")).unwrap();
        fs::write(&config.directories.sysroot.join("usr/lib/libtest.so"), b"test content").unwrap();

        let mut recipes = HashMap::new();
        recipes.insert("test-pkg".to_string(), recipe.clone());

        let manifest = create_manifest(
            &recipe,
            &source_def,
            &config,
            &staging_dir,
            Duration::from_secs(10),
            &PathBuf::from("logs/test-pkg-1.0.log"),
            &recipes,
        ).unwrap();
        manifest.save(&state_dir).unwrap();

        // Change recipe (build step command)
        let mut modified_recipe = recipe.clone();
        modified_recipe.build[0].command = "false".to_string();

        let loaded = BuildManifest::load(&state_dir, "test-pkg", "1.0").unwrap();
        let status = loaded.validate(&modified_recipe, &source_def, &config);
        assert!(!status.is_valid());
        assert!(status.reason().contains("recipe changed"));
    }

    #[test]
    fn test_manifest_invalidates_on_source_change() {
        let temp_dir = tempdir().unwrap();
        let state_dir = temp_dir.path().join("state");
        fs::create_dir_all(&state_dir).unwrap();

        let config = create_test_config();
        let recipe = create_test_recipe("test-pkg", "1.0");
        let source_def = create_test_source_def("test-pkg", "1.0");

        let staging_dir = temp_dir.path().join("staging");
        fs::create_dir_all(&staging_dir.join("usr/lib")).unwrap();
        fs::write(&staging_dir.join("usr/lib/libtest.so"), b"test content").unwrap();

        // Also populate sysroot (simulating publication)
        fs::create_dir_all(&config.directories.sysroot.join("usr/lib")).unwrap();
        fs::write(&config.directories.sysroot.join("usr/lib/libtest.so"), b"test content").unwrap();

        let mut recipes = HashMap::new();
        recipes.insert("test-pkg".to_string(), recipe.clone());

        let manifest = create_manifest(
            &recipe,
            &source_def,
            &config,
            &staging_dir,
            Duration::from_secs(10),
            &PathBuf::from("logs/test-pkg-1.0.log"),
            &recipes,
        ).unwrap();
        manifest.save(&state_dir).unwrap();

        // Change source sha256
        let mut modified_source = source_def.clone();
        modified_source.sha256 = "1111111111111111111111111111111111111111111111111111111111111111".to_string();

        let loaded = BuildManifest::load(&state_dir, "test-pkg", "1.0").unwrap();
        let status = loaded.validate(&recipe, &modified_source, &config);
        assert!(!status.is_valid());
        assert!(status.reason().contains("source changed"));
    }

    #[test]
    fn test_manifest_invalidates_on_missing_file() {
        let temp_dir = tempdir().unwrap();
        let state_dir = temp_dir.path().join("state");
        fs::create_dir_all(&state_dir).unwrap();

        let config = create_test_config();
        let recipe = create_test_recipe("test-pkg", "1.0");
        let source_def = create_test_source_def("test-pkg", "1.0");

        let staging_dir = temp_dir.path().join("staging");
        fs::create_dir_all(&staging_dir.join("usr/lib")).unwrap();
        fs::write(&staging_dir.join("usr/lib/libtest.so"), b"test content").unwrap();

        // Also populate sysroot (simulating publication)
        fs::create_dir_all(&config.directories.sysroot.join("usr/lib")).unwrap();
        fs::write(&config.directories.sysroot.join("usr/lib/libtest.so"), b"test content").unwrap();

        let mut recipes = HashMap::new();
        recipes.insert("test-pkg".to_string(), recipe.clone());

        let manifest = create_manifest(
            &recipe,
            &source_def,
            &config,
            &staging_dir,
            Duration::from_secs(10),
            &PathBuf::from("logs/test-pkg-1.0.log"),
            &recipes,
        ).unwrap();
        manifest.save(&state_dir).unwrap();

        let loaded = BuildManifest::load(&state_dir, "test-pkg", "1.0").unwrap();
        let status = loaded.validate(&recipe, &source_def, &config);
        assert!(status.is_valid());

        // Now remove the file from sysroot
        let sysroot_lib = config.directories.sysroot.join("usr/lib/libtest.so");
        fs::remove_file(&sysroot_lib).unwrap();

        let loaded = BuildManifest::load(&state_dir, "test-pkg", "1.0").unwrap();
        let status = loaded.validate(&recipe, &source_def, &config);
        assert!(!status.is_valid());
        assert!(status.reason().contains("missing"));
    }

    #[test]
    fn test_check_cache_missing() {
        let config = create_test_config();
        let recipe = create_test_recipe("test-pkg", "1.0");
        let source_def = create_test_source_def("test-pkg", "1.0");

        let status = check_cache("test-pkg", "1.0", &recipe, &source_def, &config);
        assert_eq!(status, CacheStatus::Missing);
    }

    #[test]
    fn test_dependency_fingerprints() {
        let temp_dir = tempdir().unwrap();
        let state_dir = temp_dir.path().join("state");
        fs::create_dir_all(&state_dir).unwrap();

        let mut recipes = HashMap::new();
        let dep_recipe = create_test_recipe("dep1", "1.0");
        let main_recipe = {
            let mut r = create_test_recipe("main", "1.0");
            r.depends = vec!["dep1".to_string()];
            r
        };
        recipes.insert("dep1".to_string(), dep_recipe.clone());
        recipes.insert("main".to_string(), main_recipe.clone());

        let deps = compute_dependency_fingerprints_with_recipes(&main_recipe, &recipes, &state_dir).unwrap();
        assert!(deps.contains_key("dep1"));
        assert!(!deps["dep1"].is_empty());
    }
}