use crate::reader::code::{
    cache::AstCache, languages::detect_language, parser::parse_source, prototype::PrototypeReader,
    Symbol,
};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

/// An import reference found in a file.
#[derive(Debug, Clone)]
pub struct ImportRef {
    pub name: String,
    pub resolved_path: Option<PathBuf>,
    pub line_number: usize,
}

/// A dependency entry for impact analysis.
#[derive(Debug, Clone, serde::Serialize)]
pub struct ImpactDep {
    pub path: Option<String>,
    pub resolved: bool,
    pub name: String,
    pub symbols_used: Vec<String>,
    pub at_lines: Vec<usize>,
    pub prototypes: Vec<Symbol>,
}

/// Impact analysis result for a single target file.
#[derive(Debug, Clone, serde::Serialize)]
pub struct ImpactResult {
    pub target: String,
    pub depth: usize,
    pub outbound: Vec<ImpactDep>,
    pub inbound: Vec<ImpactDep>,
}

/// Analyze cross-file dependencies for one or more target files.
pub fn analyze_impact(
    targets: &[PathBuf],
    root: &Path,
    depth: usize,
    direction: ImpactDirection,
    cache: &AstCache,
) -> anyhow::Result<Vec<ImpactResult>> {
    if depth > 1 {
        anyhow::bail!("Impact analysis depth > 1 is not supported until full multi-level dependency graph traversal is implemented; specify --depth 1");
    }
    let mut results = Vec::new();
    // Parse each source once irrespective of requested target count.
    let inbound_index = if direction == ImpactDirection::In || direction == ImpactDirection::Both {
        build_inbound_index(root)?
    } else {
        HashMap::new()
    };

    for target in targets {
        let target_str = target.to_string_lossy().to_string();
        let target_source = match std::fs::read_to_string(target) {
            Ok(s) => s,
            Err(_) => continue,
        };

        let mut outbound = Vec::new();
        let mut inbound = Vec::new();

        if direction == ImpactDirection::Out || direction == ImpactDirection::Both {
            outbound = find_outbound_deps(target, &target_source, root, cache)?;
        }
        if direction == ImpactDirection::In || direction == ImpactDirection::Both {
            let canonical = target.canonicalize().unwrap_or_else(|_| target.clone());
            inbound = inbound_index.get(&canonical).cloned().unwrap_or_default();
        }

        results.push(ImpactResult {
            target: target_str,
            depth,
            outbound,
            inbound,
        });
    }

    Ok(results)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImpactDirection {
    In,
    Out,
    Both,
}

impl std::str::FromStr for ImpactDirection {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.to_lowercase().as_str() {
            "in" => Ok(ImpactDirection::In),
            "out" => Ok(ImpactDirection::Out),
            "both" => Ok(ImpactDirection::Both),
            _ => Err(format!("Unknown direction: {}", s)),
        }
    }
}

fn find_outbound_deps(
    target: &Path,
    source: &str,
    root: &Path,
    cache: &AstCache,
) -> anyhow::Result<Vec<ImpactDep>> {
    let imports = extract_imports(target, source, root)?;
    let mut deps = Vec::new();
    let mut seen = HashSet::new();

    for imp in imports {
        let key = format!("{}:{:?}", imp.name, imp.resolved_path);
        if seen.contains(&key) {
            continue;
        }
        seen.insert(key);

        let (resolved, path_str, prototypes) = if let Some(ref resolved_path) = imp.resolved_path {
            if resolved_path.exists() {
                let protos = extract_prototypes_from_file(resolved_path, cache)?;
                (
                    true,
                    Some(resolved_path.to_string_lossy().to_string()),
                    protos,
                )
            } else {
                (false, None, Vec::new())
            }
        } else {
            (false, None, Vec::new())
        };

        deps.push(ImpactDep {
            path: path_str,
            resolved,
            name: imp.name,
            symbols_used: Vec::new(),
            at_lines: vec![imp.line_number],
            prototypes,
        });
    }

    Ok(deps)
}

fn build_inbound_index(root: &Path) -> anyhow::Result<HashMap<PathBuf, Vec<ImpactDep>>> {
    let mut index: HashMap<PathBuf, Vec<ImpactDep>> = HashMap::new();
    for file in collect_code_files(root)? {
        let Ok(canonical) = file.canonicalize() else {
            continue;
        };
        let Ok(source) = std::fs::read_to_string(&canonical) else {
            continue;
        };
        let imports = extract_imports(&canonical, &source, root)?;
        let mut by_target: HashMap<PathBuf, (Vec<String>, Vec<usize>)> = HashMap::new();
        for import in imports {
            let Some(path) = import.resolved_path else {
                continue;
            };
            let Ok(target) = path.canonicalize() else {
                continue;
            };
            if target == canonical {
                continue;
            }
            let (symbols, lines) = by_target.entry(target).or_default();
            symbols.push(import.name);
            lines.push(import.line_number);
        }
        for (target, (symbols, lines)) in by_target {
            let name = target
                .file_stem()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned();
            index.entry(target).or_default().push(ImpactDep {
                path: Some(canonical.to_string_lossy().into_owned()),
                resolved: true,
                name,
                symbols_used: symbols,
                at_lines: lines,
                prototypes: Vec::new(),
            });
        }
    }
    for entries in index.values_mut() {
        entries.sort_by(|a, b| a.path.cmp(&b.path));
    }
    Ok(index)
}

/// Extract imports from a source file. Best-effort per language.
fn extract_imports(path: &Path, source: &str, root: &Path) -> anyhow::Result<Vec<ImportRef>> {
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");

    match ext {
        "rs" => extract_rust_imports(path, source, root),
        "ts" | "tsx" | "mts" | "cts" | "js" | "jsx" | "mjs" | "cjs" => {
            extract_js_imports(path, source, root)
        }
        "py" => extract_python_imports(path, source, root),
        "java" => extract_java_imports(path, source),
        _ => Ok(Vec::new()),
    }
}

fn contained_file(root: &Path, candidate: &Path) -> Option<PathBuf> {
    if !candidate.is_file() {
        return None;
    }
    let path = candidate.canonicalize().ok()?;
    path.starts_with(root).then_some(path)
}

// Expand grouped imports and aliases without treating comments as imports.
fn rust_use_paths(
    node: tree_sitter::Node<'_>,
    source: &str,
    prefix: &str,
    output: &mut Vec<String>,
) -> anyhow::Result<()> {
    let join = |tail: &str| {
        if prefix.is_empty() {
            tail.to_string()
        } else if tail == "self" || tail.is_empty() {
            prefix.to_string()
        } else {
            format!("{prefix}::{tail}")
        }
    };
    match node.kind() {
        "use_list" => {
            let mut cursor = node.walk();
            for child in node.named_children(&mut cursor) {
                if child.kind() != "line_comment" && child.kind() != "block_comment" {
                    rust_use_paths(child, source, prefix, output)?;
                }
            }
        }
        "scoped_use_list" => {
            let path = node
                .child_by_field_name("path")
                .map(|n| n.utf8_text(source.as_bytes()))
                .transpose()?
                .unwrap_or("");
            if let Some(list) = node.child_by_field_name("list") {
                rust_use_paths(list, source, &join(path), output)?;
            }
        }
        "use_as_clause" => {
            if let Some(path) = node.child_by_field_name("path") {
                rust_use_paths(path, source, prefix, output)?;
            }
        }
        _ => output.push(join(node.utf8_text(source.as_bytes())?)),
    }
    Ok(())
}

fn rust_crate_root(root: &Path, file: &Path) -> Option<PathBuf> {
    let crate_dir = file
        .ancestors()
        .skip(1)
        .take_while(|p| p.starts_with(root))
        .find(|p| p.join("Cargo.toml").is_file())?;
    let config = crate_dir.join("Cargo.toml");
    let text = std::fs::read_to_string(config).ok()?;
    if text.len() > 1024 * 1024 {
        return None;
    }
    let manifest: toml::Value = toml::from_str(&text).ok()?;
    let mut candidates = Vec::new();
    if let Some(path) = manifest
        .get("lib")
        .and_then(|x| x.get("path"))
        .and_then(|x| x.as_str())
    {
        candidates.push(crate_dir.join(path));
    }
    if let Some(bins) = manifest.get("bin").and_then(|x| x.as_array()) {
        for bin in bins {
            if let Some(path) = bin.get("path").and_then(|x| x.as_str()) {
                candidates.push(crate_dir.join(path));
            }
        }
    }
    candidates.extend([crate_dir.join("src/lib.rs"), crate_dir.join("src/main.rs")]);
    candidates
        .into_iter()
        .filter_map(|p| contained_file(root, &p))
        .filter(|p| p.parent().is_some_and(|dir| file.starts_with(dir)))
        .max_by_key(|p| {
            (
                p == file,
                p.parent().map_or(0, |dir| dir.components().count()),
            )
        })
}

fn rust_module_dir(root: &Path, file: &Path) -> PathBuf {
    let parent = file.parent().unwrap_or(Path::new("."));
    if rust_crate_root(root, file).as_deref() == Some(file) {
        return parent.to_path_buf();
    }
    match file.file_stem().and_then(|s| s.to_str()) {
        Some("lib" | "main" | "mod") | None => parent.to_path_buf(),
        Some(stem) => parent.join(stem),
    }
}

fn resolve_rust_use(root: &Path, file: &Path, use_path: &str) -> Option<PathBuf> {
    let parts: Vec<_> = use_path.split("::").map(str::trim).collect();
    let mut base;
    let mut offset = 1;
    match parts.first().copied()? {
        "crate" => {
            base = rust_crate_root(root, file)
                .and_then(|p| p.parent().map(Path::to_path_buf))
                .unwrap_or_else(|| {
                    if file.starts_with(root.join("src")) {
                        root.join("src")
                    } else {
                        root.to_path_buf()
                    }
                });
        }
        "self" => base = rust_module_dir(root, file),
        "super" => {
            base = rust_module_dir(root, file);
            for part in &parts {
                if *part != "super" {
                    break;
                }
                base = base.parent()?.to_path_buf();
                offset += 1;
            }
            offset -= 1;
        }
        _ => return None,
    }
    if !base.starts_with(root) {
        return None;
    }
    // A suffix may be a symbol; resolve the longest existing module prefix.
    let mut resolved = None;
    for part in &parts[offset..] {
        if part.is_empty() || !part.chars().all(|c| c == '_' || c.is_alphanumeric()) {
            break;
        }
        base.push(part);
        if let Some(found) = contained_file(root, &base.with_extension("rs"))
            .or_else(|| contained_file(root, &base.join("mod.rs")))
        {
            resolved = Some(found);
        }
    }
    resolved
}

fn extract_rust_imports(path: &Path, source: &str, root: &Path) -> anyhow::Result<Vec<ImportRef>> {
    let root = root.canonicalize()?;
    let file = path.canonicalize()?;
    if !file.starts_with(&root) {
        return Ok(Vec::new());
    }
    let tree = parse_source(source, tree_sitter_rust::LANGUAGE.into())?;
    let mut nodes = vec![tree.root_node()];
    let mut imports = Vec::new();
    while let Some(node) = nodes.pop() {
        let line_number = node.start_position().row + 1;
        if node.kind() == "use_declaration" {
            let mut paths = Vec::new();
            if let Some(arg) = node.child_by_field_name("argument") {
                rust_use_paths(arg, source, "", &mut paths)?;
            }
            for name in paths {
                imports.push(ImportRef {
                    resolved_path: resolve_rust_use(&root, &file, &name),
                    name,
                    line_number,
                });
            }
        } else if node.kind() == "mod_item" && node.child_by_field_name("body").is_none() {
            if let Some(name_node) = node.child_by_field_name("name") {
                let name = name_node.utf8_text(source.as_bytes())?.to_string();
                let base = rust_module_dir(&root, &file).join(&name);
                let resolved_path = contained_file(&root, &base.with_extension("rs"))
                    .or_else(|| contained_file(&root, &base.join("mod.rs")));
                imports.push(ImportRef {
                    name,
                    resolved_path,
                    line_number,
                });
            }
        } else {
            let mut cursor = node.walk();
            let kids: Vec<_> = node.named_children(&mut cursor).collect();
            nodes.extend(kids.into_iter().rev());
        }
    }
    Ok(imports)
}

fn extract_js_imports(path: &Path, source: &str, root: &Path) -> anyhow::Result<Vec<ImportRef>> {
    let root = root.canonicalize()?;
    let file = path.canonicalize()?;
    if !file.starts_with(&root) {
        return Ok(Vec::new());
    }
    let provider =
        detect_language(path).ok_or_else(|| anyhow::anyhow!("Unsupported JS/TS grammar"))?;
    let tree = parse_source(source, (provider.grammar)())?;
    let mut nodes = vec![tree.root_node()];
    let mut imports = Vec::new();
    while let Some(node) = nodes.pop() {
        let mut specifier = None;
        match node.kind() {
            "import_statement" | "export_statement" => {
                specifier = node.child_by_field_name("source")
            }
            "call_expression" => {
                if let Some(func) = node.child_by_field_name("function") {
                    let name = func.utf8_text(source.as_bytes())?;
                    if matches!(name, "require" | "import") {
                        if let Some(args) = node.child_by_field_name("arguments") {
                            specifier = args.named_child(0).filter(|n| n.kind() == "string");
                        }
                    }
                }
            }
            _ => {}
        }
        if let Some(spec) = specifier {
            let raw = spec.utf8_text(source.as_bytes())?;
            if raw.len() >= 2 && !raw.contains('\\') {
                let name = raw[1..raw.len() - 1].to_string();
                let resolved_path = resolve_relative_path(&file, &name, &root);
                imports.push(ImportRef {
                    name,
                    resolved_path,
                    line_number: node.start_position().row + 1,
                });
            }
        }
        let mut cursor = node.walk();
        let kids: Vec<_> = node.named_children(&mut cursor).collect();
        nodes.extend(kids.into_iter().rev());
    }
    Ok(imports)
}

// Resolve explicit static Python imports, not strings/comments or runtime imports.
// The selected project root and its conventional src layout are the search roots.
// Paths that cannot be established within the project remain unresolved.
fn extract_python_imports(
    path: &Path,
    source: &str,
    root: &Path,
) -> anyhow::Result<Vec<ImportRef>> {
    let root = root.canonicalize()?;
    let file = path.canonicalize()?;
    if !file.starts_with(&root) {
        return Ok(Vec::new());
    }
    let tree = parse_source(source, tree_sitter_python::LANGUAGE.into())?;
    let mut imports = Vec::new();
    let mut nodes = vec![tree.root_node()];
    while let Some(node) = nodes.pop() {
        if matches!(node.kind(), "import_statement" | "import_from_statement") {
            let line_number = node.start_position().row + 1;
            let module = node.child_by_field_name("module_name");
            let mut cursor = node.walk();
            let names: Vec<_> = node.children_by_field_name("name", &mut cursor).collect();
            if let Some(module_node) = module {
                let module_name = python_import_text(module_node, source)?;
                let bases = python_module_bases(&root, &file, &module_name);
                let mut found = false;
                for base in bases {
                    for resolved in python_module_files(&root, &base) {
                        found = true;
                        imports.push(ImportRef {
                            name: module_name.clone(),
                            resolved_path: Some(resolved),
                            line_number,
                        });
                    }
                    // A from-import can refer to a package's submodule as well as
                    // to a symbol in its __init__.py. Retain both plausible edges.
                    if base.is_dir() {
                        for name_node in &names {
                            let name = python_import_text(*name_node, source)?;
                            if let Some(suffix) = python_dotted_path(&name) {
                                for resolved in python_module_files(&root, &base.join(suffix)) {
                                    found = true;
                                    imports.push(ImportRef {
                                        name: format!("{module_name}.{name}"),
                                        resolved_path: Some(resolved),
                                        line_number,
                                    });
                                }
                            }
                        }
                    }
                }
                if !found {
                    imports.push(ImportRef {
                        name: module_name,
                        resolved_path: None,
                        line_number,
                    });
                }
            } else {
                for name_node in names {
                    let name = python_import_text(name_node, source)?;
                    let mut found = false;
                    for base in python_module_bases(&root, &file, &name) {
                        for resolved in python_module_files(&root, &base) {
                            found = true;
                            imports.push(ImportRef {
                                name: name.clone(),
                                resolved_path: Some(resolved),
                                line_number,
                            });
                        }
                    }
                    if !found {
                        imports.push(ImportRef {
                            name,
                            resolved_path: None,
                            line_number,
                        });
                    }
                }
            }
        } else {
            let mut cursor = node.walk();
            let children: Vec<_> = node.named_children(&mut cursor).collect();
            nodes.extend(children.into_iter().rev());
        }
    }
    imports.sort_by(|a, b| {
        (a.line_number, &a.name, &a.resolved_path).cmp(&(b.line_number, &b.name, &b.resolved_path))
    });
    imports.dedup_by(|a, b| {
        a.line_number == b.line_number && a.name == b.name && a.resolved_path == b.resolved_path
    });
    Ok(imports)
}

fn python_import_text(node: tree_sitter::Node<'_>, source: &str) -> anyhow::Result<String> {
    let name = if node.kind() == "aliased_import" {
        node.child_by_field_name("name").unwrap_or(node)
    } else {
        node
    };
    Ok(name
        .utf8_text(source.as_bytes())?
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect())
}

fn python_dotted_path(name: &str) -> Option<PathBuf> {
    let mut path = PathBuf::new();
    for part in name.split('.') {
        if part.is_empty() || !part.chars().all(|c| c == '_' || c.is_alphanumeric()) {
            return None;
        }
        path.push(part);
    }
    Some(path)
}

fn python_module_bases(root: &Path, file: &Path, name: &str) -> Vec<PathBuf> {
    let dots = name.bytes().take_while(|&b| b == b'.').count();
    let suffix = &name[dots..];
    let relative = if suffix.is_empty() {
        PathBuf::new()
    } else if let Some(path) = python_dotted_path(suffix) {
        path
    } else {
        return Vec::new();
    };
    if dots == 0 {
        return vec![root.join(&relative), root.join("src").join(relative)];
    }
    let Some(mut base) = file.parent() else {
        return Vec::new();
    };
    // A src-layout source directory is a search root, not a package ancestor.
    let src = root.join("src");
    let boundary = if file.starts_with(&src) {
        src.as_path()
    } else {
        root
    };
    for _ in 1..dots {
        let Some(parent) = base.parent() else {
            return Vec::new();
        };
        if parent == boundary || !parent.starts_with(boundary) {
            return Vec::new();
        }
        base = parent;
    }
    if base == boundary || !base.starts_with(boundary) {
        return Vec::new();
    }
    vec![base.join(relative)]
}

fn python_module_files(root: &Path, base: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    if !base.starts_with(root) {
        return files;
    }
    // A package takes precedence over a same-name module in a search location.
    let package = base.join("__init__.py");
    let module = base.with_extension("py");
    let candidate = if package.is_file() { package } else { module };
    if candidate.is_file() {
        if let Ok(path) = candidate.canonicalize() {
            if path.starts_with(root) {
                files.push(path);
            }
        }
    }
    files
}

fn extract_java_imports(_path: &Path, source: &str) -> anyhow::Result<Vec<ImportRef>> {
    let mut imports = Vec::new();
    let lines: Vec<&str> = source.lines().collect();

    for (idx, line) in lines.iter().enumerate() {
        let line_number = idx + 1;
        let trimmed = line.trim();

        if trimmed.starts_with("import ") {
            let class_path = trimmed
                .strip_prefix("import ")
                .unwrap_or("")
                .trim_end_matches(';')
                .trim();
            // Map com.example.Fee -> src/main/java/com/example/Fee.java
            let parts: Vec<&str> = class_path.split('.').collect();
            if parts.len() >= 2 {
                let mut file_path = PathBuf::from("src/main/java");
                for part in &parts[..parts.len() - 1] {
                    file_path = file_path.join(part);
                }
                if let Some(last_part) = parts.last() {
                    file_path = file_path.join(format!("{}.java", last_part));
                    if file_path.exists() {
                        imports.push(ImportRef {
                            name: class_path.to_string(),
                            resolved_path: Some(file_path),
                            line_number,
                        });
                    } else {
                        imports.push(ImportRef {
                            name: class_path.to_string(),
                            resolved_path: None,
                            line_number,
                        });
                    }
                }
            }
        }
    }

    Ok(imports)
}

fn resolve_relative_path(current: &Path, import_path: &str, root: &Path) -> Option<PathBuf> {
    if !(import_path.starts_with("./") || import_path.starts_with("../")) {
        return None;
    }
    let resolved = current.parent()?.join(import_path);
    if let Some(path) = contained_file(root, &resolved) {
        return Some(path);
    }
    let ext = resolved.extension().and_then(|s| s.to_str());
    let variants: &[&str] = match ext {
        Some("js") => &["ts", "tsx", "jsx"],
        Some("mjs") => &["mts"],
        Some("cjs") => &["cts"],
        None => &["ts", "tsx", "js", "jsx", "mjs", "cjs", "mts", "cts"],
        _ => &[],
    };
    for ext in variants {
        if let Some(path) = contained_file(root, &resolved.with_extension(ext)) {
            return Some(path);
        }
    }
    for ext in &["ts", "tsx", "js", "jsx", "mjs", "cjs", "mts", "cts"] {
        if let Some(path) = contained_file(root, &resolved.join(format!("index.{ext}"))) {
            return Some(path);
        }
    }
    None
}

fn collect_code_files(root: &Path) -> anyhow::Result<Vec<PathBuf>> {
    let mut files = Vec::new();

    if root.is_file() {
        files.push(root.to_path_buf());
        return Ok(files);
    }

    let walker = crate::reader::build_standard_walker(root).build();

    for entry in walker {
        let entry = match entry {
            Ok(e) => e,
            Err(_) => continue,
        };

        if entry.file_type().map(|ft| ft.is_file()).unwrap_or(false) {
            let p = entry.path().to_path_buf();
            if detect_language(&p).is_some() {
                files.push(p);
            }
        }
    }

    Ok(files)
}

fn extract_prototypes_from_file(path: &Path, cache: &AstCache) -> anyhow::Result<Vec<Symbol>> {
    let source = std::fs::read_to_string(path)?;
    let provider = detect_language(path).ok_or_else(|| anyhow::anyhow!("Unsupported language"))?;

    let tree = {
        let metadata = std::fs::metadata(path)?;
        let mtime = metadata.modified()?;
        let path_buf = path.to_path_buf();

        if let Some(cached_tree) = cache.get(&path_buf, mtime) {
            cached_tree
        } else {
            let tree = parse_source(&source, (provider.grammar)())?;
            cache.insert(path_buf, mtime, tree.clone());
            tree
        }
    };

    let reader = PrototypeReader::new();
    reader.extract_prototypes(path, &source, &tree)
}
