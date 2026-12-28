//! Bounded native impact response pages. A page is never negative evidence.
use super::impact::ImpactResult;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::path::Path;

const DEFAULT_LIMIT: usize = 1000;
const MAX_LIMIT: usize = 2000;

#[derive(Clone, Copy)]
struct PageRequest {
    offset: usize,
    limit: usize,
    budget: usize,
}
impl PageRequest {
    fn from_args(args: &Value) -> anyhow::Result<Self> {
        let offset = args.get("offset").and_then(Value::as_u64).unwrap_or(1);
        let limit = args
            .get("limit")
            .and_then(Value::as_u64)
            .unwrap_or(DEFAULT_LIMIT as u64);
        let budget = args
            .get("byte_budget")
            .and_then(Value::as_u64)
            .unwrap_or(96 * 1024)
            .clamp(4096, 128 * 1024);
        if offset == 0 || limit == 0 || offset > 10_000_000 {
            anyhow::bail!("Invalid impact page offset/limit");
        }
        Ok(Self {
            offset: offset as usize,
            limit: (limit as usize).min(MAX_LIMIT),
            budget: budget as usize,
        })
    }
}
fn snapshot(records: &Value) -> anyhow::Result<String> {
    Ok(format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(records)?)
    ))
}
fn check_snapshot(args: &Value, actual: &str) -> anyhow::Result<()> {
    if args
        .get("snapshot")
        .and_then(Value::as_str)
        .is_some_and(|s| s != actual)
    {
        anyhow::bail!("FDX_IMPACT_SNAPSHOT_CHANGED: restart pagination at offset 1");
    }
    Ok(())
}
fn pagination(req: PageRequest, total: usize, returned: usize, hash: &str) -> Value {
    let next = req.offset.saturating_add(returned);
    json!({"offset":req.offset,"limit":req.limit,"returned":returned,"total":total,
        "has_more": next<=total, "next_offset":if next<=total {Some(next)}else{None},
        "snapshot_sha256":hash})
}
fn relative(root: &Path, path: &str) -> String {
    let p = Path::new(path);
    p.strip_prefix(root)
        .unwrap_or(p)
        .to_string_lossy()
        .into_owned()
}

/// Keep the legacy detailed result for small automatic calls. Large results,
/// explicit compact requests, and pagination return dependency paths grouped
/// per target with exact totals and a content-bound continuation.
pub fn direct_page(results: &[ImpactResult], root: &Path, args: &Value) -> anyhow::Result<Value> {
    let req = PageRequest::from_args(args)?;
    let legacy = serde_json::to_value(results)?;
    let force = args
        .get("compact")
        .and_then(Value::as_bool)
        .unwrap_or(false)
        || args.get("offset").is_some()
        || args.get("limit").is_some()
        || args.get("snapshot").is_some();
    if !force
        && results
            .iter()
            .all(|r| r.inbound.len() <= 100 && r.outbound.len() <= 100)
        && serde_json::to_vec(&legacy)?.len() <= req.budget
    {
        return Ok(legacy);
    }
    let mut entries: Vec<(usize, u8, String)> = Vec::new();
    let mut targets = Vec::new();
    for (idx, r) in results.iter().enumerate() {
        let mut incoming: Vec<_> = r
            .inbound
            .iter()
            .filter_map(|d| d.path.as_deref())
            .map(|p| relative(root, p))
            .collect();
        incoming.sort();
        incoming.dedup();
        let mut outgoing: Vec<_> = r
            .outbound
            .iter()
            .filter_map(|d| d.path.as_deref())
            .map(|p| relative(root, p))
            .collect();
        outgoing.sort();
        outgoing.dedup();
        let mut unknown: Vec<_> = r
            .outbound
            .iter()
            .filter(|d| !d.resolved)
            .map(|d| d.name.clone())
            .collect();
        unknown.sort();
        unknown.dedup();
        targets.push(json!({"target":relative(root,&r.target),"inbound_total":incoming.len(),"outbound_total":outgoing.len(),"unresolved_total":unknown.len(),
          "inbound_paths":[],"outbound_paths":[],"unresolved_imports":[]}));
        entries.extend(incoming.into_iter().map(|p| (idx, 0, p)));
        entries.extend(outgoing.into_iter().map(|p| (idx, 1, p)));
        entries.extend(unknown.into_iter().map(|p| (idx, 2, p)));
    }
    let hash = snapshot(&json!({"targets":targets,"entries":entries}))?;
    check_snapshot(args, &hash)?;
    let total = entries.len();
    let mut used = serde_json::to_vec(&targets)?.len() + 512;
    let mut returned = 0;
    for (i, k, p) in entries.iter().skip(req.offset - 1).take(req.limit) {
        let cost = serde_json::to_vec(p)?.len() + 2;
        if used + cost > req.budget {
            break;
        }
        let slot = match k {
            0 => "inbound_paths",
            1 => "outbound_paths",
            _ => "unresolved_imports",
        };
        targets[*i][slot]
            .as_array_mut()
            .expect("fixed page slot")
            .push(json!(p));
        used += cost;
        returned += 1;
    }
    if returned == 0 && req.offset <= total {
        anyhow::bail!(
            "FDX_PAGE_RECORD_TOO_LARGE: request fewer targets or a larger bounded response budget"
        );
    }
    let value = json!({"format":"impact_paths_v1","assurance":"DEGRADED","summary_only":true,
      "targets":targets,"pagination":pagination(req,total,returned,&hash)});
    if serde_json::to_vec(&value)?.len() > req.budget {
        anyhow::bail!("FDX_PAGE_RECORD_TOO_LARGE");
    }
    Ok(value)
}

/// v2 evidence may be very large. Keep precise assurance and all impacted
/// target identities, change identities and uncertainty records in compact pages.
/// Detailed evidence is available through the existing why operation.
pub fn transitive_page(value: Value, args: &Value) -> anyhow::Result<Value> {
    let req = PageRequest::from_args(args)?;
    let force = args
        .get("compact")
        .and_then(Value::as_bool)
        .unwrap_or(false)
        || args.get("offset").is_some()
        || args.get("limit").is_some()
        || args.get("snapshot").is_some();
    let keys = ["changes", "impacted", "uncertainty"];
    if !force
        && keys
            .iter()
            .all(|k| value[*k].as_array().is_none_or(|x| x.len() <= 100))
        && serde_json::to_vec(&value)?.len() <= req.budget
    {
        return Ok(value);
    }
    let mut records = Vec::new();
    for key in keys {
        if let Some(items) = value[key].as_array() {
            for item in items {
                let record = match key {
                    "changes" => {
                        json!({"id":item["id"],"file":item["file"],"symbol":item["symbol"],"change_kind":item["change_kind"],"assurance":item["assurance"]})
                    }
                    "impacted" => {
                        json!({"target":item["target"],"target_kind":item["target_kind"],"depth":item["depth"],"strength":item["strength"],"widening_reason":item["widening_reason"],"alternate_path_count":item["alternate_path_count"]})
                    }
                    _ => item.clone(),
                };
                records.push((key, record));
            }
        }
    }
    // Deterministic even if upstream map traversal varied insertion order.
    records.sort_by(|a, b| {
        a.0.cmp(b.0)
            .then_with(|| a.1.to_string().cmp(&b.1.to_string()))
    });
    let hash = snapshot(&json!({"assurance":value["assurance"],"records":records}))?;
    check_snapshot(args, &hash)?;
    let total = records.len();
    let mut result = json!({"format":"impact_v2_page","assurance":value["assurance"],"summary_only":true,"evidence_omitted":true,
        "changes":[],"impacted":[],"uncertainty":[],"totals":{"changes":value["changes"].as_array().map_or(0,Vec::len),"impacted":value["impacted"].as_array().map_or(0,Vec::len),"uncertainty":value["uncertainty"].as_array().map_or(0,Vec::len)}});
    let mut used = serde_json::to_vec(&result)?.len() + 512;
    let mut returned = 0;
    for (key, row) in records.iter().skip(req.offset - 1).take(req.limit) {
        let cost = serde_json::to_vec(row)?.len() + 2;
        if used + cost > req.budget {
            break;
        }
        result[*key]
            .as_array_mut()
            .expect("fixed page slot")
            .push(row.clone());
        used += cost;
        returned += 1;
    }
    if returned == 0 && req.offset <= total {
        anyhow::bail!("FDX_PAGE_RECORD_TOO_LARGE");
    }
    result["pagination"] = pagination(req, total, returned, &hash);
    if serde_json::to_vec(&result)?.len() > req.budget {
        anyhow::bail!("FDX_PAGE_RECORD_TOO_LARGE");
    }
    Ok(result)
}
