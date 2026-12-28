use fdx::reader::{
    code::cache::AstCache,
    impact::{analyze_impact, ImpactDirection},
    impact_page::{direct_page, transitive_page},
};
use serde_json::json;
use std::collections::BTreeSet;
#[test]
fn high_fanout_paging_and_custom_cargo_root() {
    let t = tempfile::tempdir().unwrap();
    let root = t.path();
    std::fs::write(
        root.join("Cargo.toml"),
        "[package]\nname='fixture'\nversion='0.1.0'\n[lib]\npath='m000.rs'\n",
    )
    .unwrap();
    std::fs::write(
        root.join("m000.rs"),
        "pub mod m000 {pub use super::calc;}\npub fn calc(){}",
    )
    .unwrap();
    for i in 1..250 {
        std::fs::write(root.join(format!("m{i:03}.rs")), "use crate::m000::calc;\n").unwrap();
    }
    let native = analyze_impact(
        &[root.join("m000.rs")],
        root,
        1,
        ImpactDirection::In,
        &AstCache::new(),
    )
    .unwrap();
    assert_eq!(native[0].inbound.len(), 249);
    let page = direct_page(&native, root, &json!({})).unwrap();
    assert_eq!(page["pagination"]["total"], 249);
    assert_eq!(page["pagination"]["has_more"], false);
    assert_eq!(
        page["targets"][0]["inbound_paths"]
            .as_array()
            .unwrap()
            .len(),
        249
    );
    let mut found = BTreeSet::new();
    let mut offset = 1;
    let mut hash = None;
    loop {
        let p = direct_page(
            &native,
            root,
            &json!({"limit":70,"offset":offset,"snapshot":hash}),
        )
        .unwrap();
        for f in p["targets"][0]["inbound_paths"].as_array().unwrap() {
            assert!(found.insert(f.as_str().unwrap().to_owned()));
        }
        hash = Some(
            p["pagination"]["snapshot_sha256"]
                .as_str()
                .unwrap()
                .to_owned(),
        );
        if let Some(n) = p["pagination"]["next_offset"].as_u64() {
            offset = n;
        } else {
            break;
        }
    }
    assert_eq!(found.len(), 249);
    assert!(direct_page(&native, root, &json!({"offset":1,"snapshot":"wrong"})).is_err());
}
#[test]
fn v2_page_retains_all_records_and_avoids_huge_evidence() {
    let impacted:Vec<_>=(0..1500).map(|i|json!({"target":format!("src/mod{i}.rs"),"depth":1,"strength":"Precise","primary_path":"x".repeat(4096)})).collect();
    let original = json!({"assurance":"DEGRADED","changes":[{"id":"x","file":"src/root.rs"}],"impacted":impacted,"uncertainty":[{"FallbackUsed":"fixture"}]});
    let mut seen = BTreeSet::new();
    let mut offset = 1;
    let mut count = 0;
    loop {
        let p = transitive_page(
            original.clone(),
            &json!({"limit":500,"offset":offset,"byte_budget":16384}),
        )
        .unwrap();
        assert!(serde_json::to_vec(&p).unwrap().len() <= 16384);
        assert!(p["evidence_omitted"].as_bool().unwrap());
        assert_eq!(p["pagination"]["total"], 1502);
        count += p["pagination"]["returned"].as_u64().unwrap();
        for x in p["impacted"].as_array().unwrap() {
            assert!(seen.insert(x["target"].as_str().unwrap().to_owned()));
        }
        if let Some(n) = p["pagination"]["next_offset"].as_u64() {
            offset = n;
        } else {
            break;
        }
    }
    assert_eq!(count, 1502);
    assert_eq!(seen.len(), 1500);
}
