use crate::build::BuildRecipe;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fmt;

/// Represents a complete build plan for a target package and its dependencies.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[allow(dead_code)]
pub struct BuildPlan {
    /// The originally requested target package.
    pub target: String,
    /// Ordered list of packages to build (dependencies first, then target).
    pub packages: Vec<BuildPlanEntry>,
    /// Whether the plan contains any packages that need building (always true for new builds).
    pub has_work: bool,
}

impl BuildPlan {
    /// Returns the total number of packages in the plan.
    #[allow(dead_code)]
    pub fn total_packages(&self) -> usize {
        self.packages.len()
    }

    /// Returns the number of dependency packages (excluding the target).
    #[allow(dead_code)]
    pub fn dependency_count(&self) -> usize {
        self.packages.iter().filter(|e| e.is_dependency).count()
    }

    /// Returns the target package entry.
    #[allow(dead_code)]
    pub fn target_entry(&self) -> Option<&BuildPlanEntry> {
        self.packages.iter().find(|e| e.is_target)
    }

    /// Returns all dependency entries in build order.
    #[allow(dead_code)]
    pub fn dependencies(&self) -> Vec<&BuildPlanEntry> {
        self.packages.iter().filter(|e| e.is_dependency).collect()
    }
}

impl fmt::Display for BuildPlan {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(f, "Build Plan for {}", self.target)?;
        writeln!(f, "=========================")?;
        writeln!(f, "Total packages: {}", self.total_packages())?;
        writeln!(f, "Dependencies:   {}", self.dependency_count())?;
        writeln!(f)?;

        writeln!(f, "Build Order:")?;
        for (i, entry) in self.packages.iter().enumerate() {
            let marker = if entry.is_target {
                "[TARGET]"
            } else {
                "[DEP]  "
            };
            writeln!(
                f,
                "  {:2}. {} {} {}",
                i + 1,
                marker,
                entry.name,
                entry.version
            )?;
        }

        Ok(())
    }
}

/// A single entry in a build plan.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[allow(dead_code)]
pub struct BuildPlanEntry {
    /// Package name.
    pub name: String,
    /// Package version.
    pub version: String,
    /// Whether this is the originally requested target package.
    pub is_target: bool,
    /// Whether this is a transitive dependency.
    pub is_dependency: bool,
}

/// Resolves the transitive closure of dependencies for a target package.
///
/// Returns packages in topological order (dependencies before dependents).
/// The target package itself is included as the last entry.
#[allow(dead_code)]
pub fn resolve_dependencies(
    target: &str,
    recipes: &HashMap<String, BuildRecipe>,
) -> Result<Vec<BuildPlanEntry>, String> {
    // First, check if target exists
    if !recipes.contains_key(target) {
        return Err(format!("target package '{}' not found in recipes", target));
    }

    // Track visited state: 0 = unvisited, 1 = visiting (for cycle detection), 2 = visited
    let mut visited: HashMap<String, u8> = HashMap::new();
    let mut order: Vec<String> = Vec::new();

    fn visit(
        name: &str,
        recipes: &HashMap<String, BuildRecipe>,
        visited: &mut HashMap<String, u8>,
        order: &mut Vec<String>,
    ) -> Result<(), String> {
        match visited.get(name) {
            Some(1) => {
                return Err(format!("circular dependency detected involving '{}'", name));
            }
            Some(2) => return Ok(()),
            _ => {}
        }

        visited.insert(name.to_string(), 1);

        if let Some(recipe) = recipes.get(name) {
            for dep in &recipe.depends {
                // Verify dependency exists
                if !recipes.contains_key(dep) {
                    return Err(format!(
                        "package '{}' depends on missing package '{}'",
                        name, dep
                    ));
                }
                visit(dep, recipes, visited, order)?;
            }
        }

        visited.insert(name.to_string(), 2);
        order.push(name.to_string());
        Ok(())
    }

    // Start DFS from target
    visit(target, recipes, &mut visited, &mut order)?;

    // Convert to BuildPlanEntry
    let mut entries = Vec::with_capacity(order.len());
    for (i, name) in order.iter().enumerate() {
        let recipe = &recipes[name];
        entries.push(BuildPlanEntry {
            name: name.clone(),
            version: recipe.version.clone(),
            is_target: i == order.len() - 1, // Last one is the target
            is_dependency: i < order.len() - 1,
        });
    }

    Ok(entries)
}

/// Generates a build plan for a target package.
#[allow(dead_code)]
pub fn generate_build_plan(
    target: &str,
    recipes: &HashMap<String, BuildRecipe>,
) -> Result<BuildPlan, String> {
    let packages = resolve_dependencies(target, recipes)?;
    let has_work = !packages.is_empty();

    Ok(BuildPlan {
        target: target.to_string(),
        packages,
        has_work,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::build::{BuildRecipe, BuildStep, BuildType};
    use std::collections::HashMap;

    fn create_recipe(name: &str, depends: Vec<&str>) -> BuildRecipe {
        BuildRecipe {
            name: name.to_string(),
            version: "1.0".to_string(),
            source: format!("src-{}", name),
            depends: depends.into_iter().map(String::from).collect(),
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

    #[test]
    fn test_resolve_dependencies_no_deps() {
        let recipes = HashMap::from([("pkg-a".to_string(), create_recipe("pkg-a", vec![]))]);

        let plan = generate_build_plan("pkg-a", &recipes).unwrap();
        assert_eq!(plan.total_packages(), 1);
        assert_eq!(plan.dependency_count(), 0);
        assert!(plan.target_entry().unwrap().is_target);
    }

    #[test]
    fn test_resolve_dependencies_one_dep() {
        let recipes = HashMap::from([
            ("pkg-a".to_string(), create_recipe("pkg-a", vec![])),
            ("pkg-b".to_string(), create_recipe("pkg-b", vec!["pkg-a"])),
        ]);

        let plan = generate_build_plan("pkg-b", &recipes).unwrap();
        assert_eq!(plan.total_packages(), 2);
        assert_eq!(plan.dependency_count(), 1);

        let deps = plan.dependencies();
        assert_eq!(deps[0].name, "pkg-a");
        assert!(deps[0].is_dependency);
        assert!(!deps[0].is_target);

        let target = plan.target_entry().unwrap();
        assert_eq!(target.name, "pkg-b");
        assert!(target.is_target);
    }

    #[test]
    fn test_resolve_dependencies_multi_dep() {
        let recipes = HashMap::from([
            ("pkg-a".to_string(), create_recipe("pkg-a", vec![])),
            ("pkg-b".to_string(), create_recipe("pkg-b", vec![])),
            (
                "pkg-c".to_string(),
                create_recipe("pkg-c", vec!["pkg-a", "pkg-b"]),
            ),
        ]);

        let plan = generate_build_plan("pkg-c", &recipes).unwrap();
        assert_eq!(plan.total_packages(), 3);
        assert_eq!(plan.dependency_count(), 2);

        // Dependencies should come before target
        let dep_names: Vec<&str> = plan
            .dependencies()
            .iter()
            .map(|d| d.name.as_str())
            .collect();
        assert!(dep_names.contains(&"pkg-a"));
        assert!(dep_names.contains(&"pkg-b"));
    }

    #[test]
    fn test_resolve_dependencies_chain() {
        let recipes = HashMap::from([
            ("pkg-a".to_string(), create_recipe("pkg-a", vec![])),
            ("pkg-b".to_string(), create_recipe("pkg-b", vec!["pkg-a"])),
            ("pkg-c".to_string(), create_recipe("pkg-c", vec!["pkg-b"])),
        ]);

        let plan = generate_build_plan("pkg-c", &recipes).unwrap();
        assert_eq!(plan.total_packages(), 3);

        // Order should be: pkg-a, pkg-b, pkg-c
        let names: Vec<&str> = plan.packages.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, vec!["pkg-a", "pkg-b", "pkg-c"]);
    }

    #[test]
    fn test_resolve_dependencies_shared_dep() {
        // Diamond: A depends on B and C, both depend on D
        let recipes = HashMap::from([
            ("pkg-d".to_string(), create_recipe("pkg-d", vec![])),
            ("pkg-b".to_string(), create_recipe("pkg-b", vec!["pkg-d"])),
            ("pkg-c".to_string(), create_recipe("pkg-c", vec!["pkg-d"])),
            (
                "pkg-a".to_string(),
                create_recipe("pkg-a", vec!["pkg-b", "pkg-c"]),
            ),
        ]);

        let plan = generate_build_plan("pkg-a", &recipes).unwrap();
        assert_eq!(plan.total_packages(), 4);
        assert_eq!(plan.dependency_count(), 3);

        // D should be built before B and C, which should be built before A
        let names: Vec<&str> = plan.packages.iter().map(|p| p.name.as_str()).collect();
        let d_idx = names.iter().position(|&n| n == "pkg-d").unwrap();
        let b_idx = names.iter().position(|&n| n == "pkg-b").unwrap();
        let c_idx = names.iter().position(|&n| n == "pkg-c").unwrap();
        let a_idx = names.iter().position(|&n| n == "pkg-a").unwrap();

        assert!(d_idx < b_idx, "D must be before B");
        assert!(d_idx < c_idx, "D must be before C");
        assert!(b_idx < a_idx, "B must be before A");
        assert!(c_idx < a_idx, "C must be before A");
    }

    #[test]
    fn test_resolve_dependencies_missing_dep() {
        let recipes =
            HashMap::from([("pkg-a".to_string(), create_recipe("pkg-a", vec!["missing"]))]);

        let result = generate_build_plan("pkg-a", &recipes);
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("missing"));
    }

    #[test]
    fn test_resolve_dependencies_circular() {
        let recipes = HashMap::from([
            ("pkg-a".to_string(), create_recipe("pkg-a", vec!["pkg-b"])),
            ("pkg-b".to_string(), create_recipe("pkg-b", vec!["pkg-a"])),
        ]);

        let result = generate_build_plan("pkg-a", &recipes);
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("circular"));
    }

    #[test]
    fn test_resolve_dependencies_target_not_found() {
        let recipes = HashMap::from([("pkg-a".to_string(), create_recipe("pkg-a", vec![]))]);

        let result = generate_build_plan("nonexistent", &recipes);
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("not found"));
    }

    #[test]
    fn test_build_plan_display() {
        let recipes = HashMap::from([
            ("zlib".to_string(), create_recipe("zlib", vec![])),
            ("gcc".to_string(), create_recipe("gcc", vec!["zlib"])),
        ]);

        let plan = generate_build_plan("gcc", &recipes).unwrap();
        let display = format!("{}", plan);

        assert!(display.contains("Build Plan for gcc"));
        assert!(display.contains("[DEP]"));
        assert!(display.contains("[TARGET]"));
        assert!(display.contains("zlib"));
        assert!(display.contains("gcc"));
    }
}
