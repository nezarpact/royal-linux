# Build-State Management and Caching — Design Proposal

## Phase 1: Investigation Summary

### Current Architecture

**Directories** (from `config.rs`):
- `workspace` (root)
- `source` → `workspace/sources` (persistent source extraction)
- `build` → `workspace/build` (ephemeral per-package build directories)
- `sysroot` → `workspace/sysroot` (final installed files)
- `staging` → `workspace/staging` (temporary staging before sysroot publish)
- `logs` → `workspace/logs` (build logs)

**Build Process** (`build.rs`):
1. Source extracted to persistent `source_dir`
2. Source copied to ephemeral `build_dir/src` (regular copy, not hardlinks)
3. Build executes in `build_dir/src` (in-tree) or `build_dir/build` (out-of-tree)
4. Install steps write to `staging_dir` with `DESTDIR`
4. `atomic_publish_to_sysroot()` merges staging → sysroot atomically
5. On success: staging removed, build_dir optionally kept
6. Returns `BuildResultInfo`: name, version, build_dir, staging_dir, log_path, success

**Recipe** (`build.rs`):
- Fields: name, version, source, depends, build[], install[], env, workdir, build_type

**Source** (`source.rs`):
- Fields: name, version, url, sha256, archive
- `cache_key()` = `name-version-sha256` (already a good fingerprint)

**Build Plan** (`build_plan.rs`):
- `BuildPlan`: target, packages (Vec<BuildPlanEntry>), has_work
- `BuildPlanEntry`: name, version, is_target, is_dependency

---

## Phase 2: Manifest Design

### 2.1 Manifest Location

```
workspace/state/{package-name}-{version}.toml
```

- **Outside ephemeral directories** — not in `build/`, `staging/`, or `logs/`
- **Per-package** — one manifest per package version
- **Atomic writes** — write to temp file, rename on success
- **TOML format** — human-readable, matches existing config style

### 2.2 Manifest Structure

```toml
# Manifest schema version (increment on breaking changes)
schema_version = 1

# Package identity
[package]
name = "zlib"
version = "1.4"

# Fingerprints (SHA-256 hex)
[fingerprints]
recipe = "a1b2c3d4..."      # Hash of recipe fields affecting build output
source = "e5f6g7h8..."      # Source cache_key (name-version-sha256)
build_config = "i9j0k1l2..." # Hash of relevant build config (opt_level, cflags, etc.)
target_config = "m3n4o5p6..." # target.triplet() hash
dependencies = { "zlib" = "q7r8s9t0..." }  # Dep name → dep's manifest fingerprint

# Installed file inventory (relative to sysroot)
[[files]]
path = "usr/lib/libz.so.1.4"
hash = "sha256:abcdef123456..."
type = "file"

[[files]]
path = "usr/lib/libz.so"
hash = ""  # symlinks don't need content hash
type = "symlink"
target = "libz.so.1.4"

[[files]]
path = "usr/include/zlib.h"
hash = "sha256:78901234abcd..."
type = "file"

# Metadata
[metadata]
built_at = "2026-11-14T14:23:26.541Z"  # RFC3339
published_at = "2026-11-14T14:23:29.123Z"  # RFC3339
build_duration_ms = 2582
log_path = "workspace/logs/zlib-1.4.log"
```

### 2.3 Fingerprint Generation

| Fingerprint | Input | Method |
|-------------|-------|--------|
| **recipe** | Recipe fields affecting output: `name`, `version`, `source`, `depends` (sorted), `build[]` (commands, args, env, workdir), `install[]`, `env`, `workdir`, `build_type` | Serialize to canonical JSON, SHA-256 |
| **source** | `SourceDefinition.cache_key()` | Already stable: `name-version-sha256` |
| **build_config** | `opt_level`, `cflags`, `cxxflags`, `ldflags` (sorted) | Serialize, SHA-256 |
| **target_config** | `target.triplet()` | SHA-256 of triplet string |
| **dependencies** | Each dep's manifest `fingerprint` field (or computed if no manifest) | Map dep_name → dep_fingerprint |

**Excluded from fingerprints** (don't affect build output):
- `jobs`, `verbose`, `keep_on_failure`
- Host config (arch/os/vendor detected at runtime)
- Log paths, timestamps

### 2.4 Dependency Fingerprints

For each declared dependency in `recipe.depends`:
- If dependency has a valid manifest → use its `fingerprints.recipe` (or a composite fingerprint)
- If dependency has no manifest → compute expected fingerprint from current recipe/source/config
- Store in manifest as `dependencies = { "dep-name" = "fingerprint" }`

This ensures **transitive cache invalidation**: if dep's recipe changes, its fingerprint changes, invalidating dependents.

---

## Phase 3: Cache Validation Algorithm

### 3.1 Validation Steps (all must pass)

```rust
fn validate_cache(manifest: &BuildManifest, recipe: &BuildRecipe, source_def: &SourceDefinition, config: &Config) -> CacheStatus {
    // 1. Schema version
    if manifest.schema_version != CURRENT_SCHEMA_VERSION {
        return CacheStatus::Invalid("schema version mismatch");
    }

    // 2. Recipe fingerprint
    let expected_recipe_fp = compute_recipe_fingerprint(recipe);
    if manifest.fingerprints.recipe != expected_recipe_fp {
        return CacheStatus::Invalid("recipe changed");
    }

    // 3. Source fingerprint
    let expected_source_fp = source_def.cache_key();
    if manifest.fingerprints.source != expected_source_fp {
        return CacheStatus::Invalid("source changed");
    }

    // 4. Build config fingerprint
    let expected_build_fp = compute_build_config_fingerprint(&config.build);
    if manifest.fingerprints.build_config != expected_build_fp {
        return CacheStatus::Invalid("build config changed");
    }

    // 5. Target config fingerprint
    let expected_target_fp = compute_target_fingerprint(&config.target);
    if manifest.fingerprints.target_config != expected_target_fp {
        return CacheStatus::Invalid("target config changed");
    }

    // 6. Dependency fingerprints
    for dep_name in &recipe.depends {
        let dep_manifest = load_manifest(dep_name)?;
        let dep_fp = dep_manifest.fingerprints.recipe; // or composite
        if manifest.fingerprints.dependencies.get(dep_name) != Some(&dep_fp) {
            return CacheStatus::Invalid(format!("dependency {} changed", dep_name));
        }
    }

    // 7. Installed files verification
    for file in &manifest.files {
        let sysroot_path = config.directories.sysroot.join(&file.path);
        if !sysroot_path.exists() {
            return CacheStatus::Invalid(format!("installed file missing: {}", file.path));
        }
        if file.type == "file" && !file.hash.is_empty() {
            let actual_hash = compute_file_hash(&sysroot_path)?;
            if actual_hash != file.hash {
                return CacheStatus::Invalid(format!("installed file modified: {}", file.path));
            }
        }
        if file.type == "symlink" {
            let target = fs::read_link(&sysroot_path)?;
            if target != PathBuf::from(&file.target) {
                return CacheStatus::Invalid(format!("symlink target changed: {}", file.path));
            }
        }
    }

    // 8. Publication status
    if !manifest.metadata.published_at.is_some() {
        return CacheStatus::Invalid("publication incomplete");
    }

    CacheStatus::Valid
}
```

### 3.2 Cache Status Enum

```rust
enum CacheStatus {
    Valid,
    Invalid(String),
    Missing,  // No manifest found
    Corrupt,  // Manifest unreadable/parseable
}
```

---

## Phase 4: Safe Build Lifecycle

### 4.1 Enhanced Build Flow

```rust
fn build_with_caching(&mut self, plan: &BuildPlan, force: bool) -> Vec<BuildResult<BuildResultInfo>> {
    let mut results = Vec::new();
    let mut failed = HashSet::new();

    for entry in &plan.packages {
        let name = &entry.name;

        // Check if any dependency failed
        if has_failed_dep(name, &failed) {
            results.push(Err(dependency_failed_error(name)));
            failed.insert(name.clone());
            continue;
        }

        // Check cache (unless --force)
        let cache_status = if force {
            CacheStatus::Invalid("forced rebuild")
        } else {
            validate_cache_for_package(name)?
        };

        match cache_status {
            CacheStatus::Valid => {
                println!("{} {} [cached]", name, version);
                results.push(Ok(cached_build_result(name, version)));
            }
            CacheStatus::Invalid(reason) | CacheStatus::Missing | CacheStatus::Corrupt => {
                println!("{} {} [building: {}]", name, version, reason);
                let result = self.build(name, keep_on_failure);
                if result.is_err() { failed.insert(name.clone()); }
                results.push(result);
            }
        }
    }
    results
}
```

### 4.2 Manifest Writing (Atomic, Post-Publication)

```rust
fn write_manifest(&self, recipe: &BuildRecipe, staging_dir: &Path, build_duration: Duration) -> BuildResult<()> {
    // 1. Collect installed files from staging_dir
    let files = inventory_staging_dir(staging_dir)?;

    // 2. Compute all fingerprints
    let fingerprints = Fingerprints {
        recipe: compute_recipe_fingerprint(recipe),
        source: self.get_source_def(recipe)?.cache_key(),
        build_config: compute_build_config_fingerprint(&self.config.build),
        target_config: compute_target_fingerprint(&self.config.target),
        dependencies: compute_dep_fingerprints(recipe)?,
    };

    // 3. Create manifest
    let manifest = BuildManifest {
        schema_version: CURRENT_SCHEMA_VERSION,
        package: PackageInfo { name: recipe.name.clone(), version: recipe.version.clone() },
        fingerprints,
        files,
        metadata: ManifestMetadata {
            built_at: chrono::Local::now().to_rfc3339(),
            published_at: chrono::Local::now().to_rfc3339(),
            build_duration_ms: build_duration.as_millis() as u64,
            log_path: self.log_path(recipe).display().to_string(),
        },
    };

    // 4. Atomic write: temp file → rename
    let state_dir = self.config.directories.workspace.join("state");
    fs::create_dir_all(&state_dir)?;
    let manifest_path = state_dir.join(format!("{}-{}.toml", recipe.name, recipe.version));
    let temp_path = state_dir.join(format!(".{}-{}.toml.tmp", recipe.name, recipe.version, process::id()));
    
    let content = toml::to_string_pretty(&manifest)?;
    fs::write(&temp_path, content)?;
    fs::rename(&temp_path, &manifest_path)?;  // Atomic on same filesystem

    Ok(())
}
```

### 4.3 Handling Interruptions/Failures

- **No manifest written** if build/install/publish fails
- **Partial build** leaves no valid manifest → next run rebuilds
- **Failed publication** → manifest not written, staging preserved (if `keep_on_failure`)
- **Corrupt manifest** → treated as `CacheStatus::Corrupt` → rebuild

---

## Phase 5: CLI Integration

### 5.1 New Flags

| Flag | Purpose |
|------|---------|
| `--force` | Ignore cache, rebuild all packages in plan |
| `--show-cache` | In build plan, show `[cached]` vs `[build]` status |
| `bootstrap status <pkg>` | Show build state: cached/needs-rebuild/missing, fingerprints |
| `bootstrap invalidate <pkg>` | Remove package's manifest, force rebuild next time |

### 5.2 Build Plan Display Enhancement

```
Build Plan for gcc
=========================
Total packages: 6
Dependencies:   5

Build Order:
   1. [DEP]   zlib 1.4         [cached]
   2. [DEP]   binutils 2.43.1   [build: recipe changed]
   3. [DEP]   gmp 6.3.0         [cached]
   4. [DEP]   mpfr 4.2.1        [build: source changed]
   5. [DEP]   mpc 1.3.1         [cached]
   6. [TARGET] gcc 14.2.0       [build: dependency invalidated]
```

### 5.3 Backward Compatibility

- Existing commands unchanged
- No cache → behaves like current (always builds)
- Cache only used when valid manifest exists
- `--force` explicitly bypasses cache

---

## File Changes Required

### New Files
1. `src/build_state.rs` — Manifest structs, fingerprint computation, validation, I/O
2. `src/build_state/` (directory for sub-modules if needed)

### Modified Files
1. `src/config.rs` — Add `state` directory to `DirectoryConfig`
2. `src/build.rs` — Integrate cache check in `build_with_deps`, write manifest on success
3. `src/build_plan.rs` — Add `cache_status` field to `BuildPlanEntry`
4. `src/main.rs` — Add `--force`, `--show-cache`, `status`/`invalidate` commands
4. `Cargo.toml` — No new dependencies needed (use existing `sha2`, `serde`, `toml`)

---

## Testing Strategy

### Unit Tests (in `build_state.rs`)
- `compute_recipe_fingerprint` stability
- `compute_build_config_fingerprint` excludes irrelevant fields
- `validate_cache` detects all invalidation cases
- Manifest serialization round-trip
- Atomic write safety

### Integration Tests
- Valid cache reuse (build twice, second skips)
- Recipe change invalidates cache
- Source change invalidates cache
- Build config change invalidates cache
- Target config change invalidates cache
- Dependency change invalidates dependent
- Missing installed file invalidates cache
- Modified installed file invalidates cache
- Interrupted build leaves no valid manifest
- Failed publication leaves no manifest
- Invalid manifest version handled
- Corrupt manifest handled
- Multiple independent packages with separate manifests

---

## Constraints Checklist

- [ ] Preserve existing functionality
- [ ] No persistent state in ephemeral build directories
- [ ] No silent acceptance of invalid cache entries
- [ ] No weakening of sysroot publication safety
- [ ] Avoid unnecessary dependencies
- [ ] No remote caching
- [ ] No parallel builds in this milestone
- [ ] No modification of unrelated functionality
- [ ] No commit or push

---

## Next Steps

Awaiting approval to proceed with implementation.