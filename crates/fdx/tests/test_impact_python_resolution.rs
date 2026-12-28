use fdx::reader::{
    code::cache::AstCache,
    impact::{analyze_impact, ImpactDirection},
};
use std::{collections::BTreeSet, path::Path};

fn write(root: &Path, file: &str, source: &str) {
    let path = root.join(file);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, source).unwrap();
}
fn inbound(root: &Path, target: &str) -> BTreeSet<String> {
    analyze_impact(
        &[root.join(target)],
        root,
        1,
        ImpactDirection::In,
        &AstCache::new(),
    )
    .unwrap()
    .remove(0)
    .inbound
    .into_iter()
    .map(|d| {
        Path::new(&d.path.unwrap())
            .strip_prefix(root)
            .unwrap()
            .to_string_lossy()
            .into_owned()
    })
    .collect()
}
#[test]
fn forty_absolute_importers() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    write(root, "calculator.py", "def calculate(x): return x\n");
    let expected: BTreeSet<_> = (0..40)
        .map(|i| {
            let name = format!("consumer_{i}.py");
            write(
                root,
                &name,
                "from calculator import calculate\ncalculate(1)\n",
            );
            name
        })
        .collect();
    write(
        root,
        "decoy.py",
        "# from calculator import calculate\ntext = '''\nfrom calculator import calculate\n'''\n",
    );
    assert_eq!(inbound(root, "calculator.py"), expected);
}
#[test]
fn packages_aliases_relative_imports_and_src_layout() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    write(root, "src/pkg/__init__.py", "");
    write(root, "src/pkg/math.py", "def add(x): return x\n");
    write(root, "src/pkg/nested/__init__.py", "");
    write(
        root,
        "src/pkg/nested/relative.py",
        "from .. import math as m\nfrom ..math import (\n add,\n)\n",
    );
    write(root, "src/pkg/local.py", "from .math import add\n");
    write(
        root,
        "main.py",
        "import os, pkg.math as maths\nfrom pkg import math\n",
    );
    write(
        root,
        "src/pkg/decoy.py",
        "from .nested import missing\nfrom ...pkg.math import add\n",
    );
    assert_eq!(
        inbound(root, "src/pkg/math.py"),
        ["main.py", "src/pkg/local.py", "src/pkg/nested/relative.py"]
            .into_iter()
            .map(String::from)
            .collect()
    );
}
#[cfg(unix)]
#[test]
fn symlink_escape_does_not_resolve() {
    let tmp = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    write(outside.path(), "outside.py", "x = 1");
    let root = tmp.path();
    std::os::unix::fs::symlink(outside.path().join("outside.py"), root.join("escaped.py")).unwrap();
    write(root, "main.py", "from escaped import x\n");
    let result = analyze_impact(
        &[root.join("main.py")],
        root,
        1,
        ImpactDirection::Out,
        &AstCache::new(),
    )
    .unwrap()
    .remove(0);
    assert!(result.outbound.iter().all(|d| !d.resolved));
}

#[test]
fn js_and_ts_static_reexports_and_literal_calls() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    write(root, "src/target.ts", "export const calc = 1;\n");
    write(
        root,
        "src/multiline.ts",
        "import {\n calc\n} from './target.js';\n",
    );
    write(root, "src/barrel.ts", "export { calc } from './target';\n");
    write(root, "src/common.cjs", "const m = require('./target');\n");
    write(root, "src/dynamic.mjs", "const m = import('./target');\n");
    write(root, "src/side.ts", "import './target';\n");
    write(
        root,
        "src/decoy.ts",
        "const s = \"require('./target')\";\n// import './target';\n",
    );
    assert_eq!(
        inbound(root, "src/target.ts"),
        [
            "src/multiline.ts",
            "src/barrel.ts",
            "src/common.cjs",
            "src/dynamic.mjs",
            "src/side.ts"
        ]
        .into_iter()
        .map(String::from)
        .collect()
    );
}
#[test]
fn rust_crate_import_symbols_and_grouped_imports() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    write(
        root,
        "Cargo.toml",
        "[package]\nname='test'\nversion='0.1.0'\n",
    );
    write(
        root,
        "src/lib.rs",
        "pub mod math;\nmod consumer;\nmod grouped;\n",
    );
    write(root, "src/math.rs", "pub fn calc() {}\npub fn other() {}\n");
    write(root, "src/consumer.rs", "use crate::math::calc;\n");
    write(
        root,
        "src/grouped.rs",
        "use crate::math::{calc as c, other};\n",
    );
    write(
        root,
        "src/decoy.rs",
        "// use crate::math::calc;\nconst S: &str = \"use crate::math::calc;\";\n",
    );
    assert_eq!(
        inbound(root, "src/math.rs"),
        ["src/lib.rs", "src/consumer.rs", "src/grouped.rs"]
            .into_iter()
            .map(String::from)
            .collect()
    );
}

#[test]
fn typescript_module_extensions_resolve_in_both_directions() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    write(root, "src/helper.mts", "export const a = 1;\n");
    write(root, "src/other.cts", "export const b = 2;\n");
    write(
        root,
        "src/main.ts",
        "import {a} from './helper.mjs';\nimport {b} from './other.cjs';\n",
    );
    write(root, "src/reexport.mts", "export {b} from './other.cjs';\n");
    assert_eq!(
        inbound(root, "src/helper.mts"),
        BTreeSet::from(["src/main.ts".to_owned()])
    );
    assert_eq!(
        inbound(root, "src/other.cts"),
        BTreeSet::from(["src/main.ts".to_owned(), "src/reexport.mts".to_owned()])
    );
    let result = analyze_impact(
        &[root.join("src/main.ts")],
        root,
        1,
        ImpactDirection::Both,
        &AstCache::new(),
    )
    .unwrap();
    assert_eq!(result[0].outbound.iter().filter(|d| d.resolved).count(), 2);
}
