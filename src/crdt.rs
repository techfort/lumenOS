use std::collections::BTreeMap;

use anyhow::Context;
use base64::{engine::general_purpose::STANDARD, Engine};
use redb::Database;
use serde::{Deserialize, Serialize};

use crate::merge_policies::{apply_edge_policy, policy_for, MergeReport};
use crate::storage;
use crate::types::{Edge, Node, NodeId};

// ─── VectorClock ──────────────────────────────────────────────────────────────

/// Maps hex(pubkey) → sequence number. Serializes directly as a JSON object.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct VectorClock(pub BTreeMap<String, u64>);

impl VectorClock {
    pub fn new() -> Self {
        VectorClock(BTreeMap::new())
    }

    /// Build from the local database's vector_clock table.
    pub fn from_db(db: &Database) -> anyhow::Result<Self> {
        let raw = storage::read_vector_clock(db)?;
        let mut map = BTreeMap::new();
        for (pubkey, seq) in raw {
            map.insert(hex::encode(pubkey), seq);
        }
        Ok(VectorClock(map))
    }

    /// Look up the sequence for a given pubkey (returns 0 if unknown).
    pub fn get(&self, pubkey_hex: &str) -> u64 {
        self.0.get(pubkey_hex).copied().unwrap_or(0)
    }

    /// Component-wise maximum (in-place).
    pub fn merge_with(&mut self, other: &VectorClock) {
        for (key, &seq) in &other.0 {
            let entry = self.0.entry(key.clone()).or_insert(0);
            if seq > *entry {
                *entry = seq;
            }
        }
    }

    /// Encode as hex(JSON) — a single shell-friendly token for --since.
    pub fn to_hex(&self) -> anyhow::Result<String> {
        let json = serde_json::to_string(self).context("serialize vc to json")?;
        Ok(hex::encode(json.as_bytes()))
    }

    /// Decode from hex(JSON).
    pub fn from_hex(s: &str) -> anyhow::Result<Self> {
        let bytes = hex::decode(s).context("decode vc hex")?;
        let json = String::from_utf8(bytes).context("vc hex is not utf-8")?;
        serde_json::from_str(&json).context("deserialize vc json")
    }
}

// ─── DeltaSet ─────────────────────────────────────────────────────────────────

#[derive(Debug, Serialize, Deserialize)]
pub struct DeltaSet {
    pub vector_clock: VectorClock,
    pub nodes: Vec<String>, // base64(bincode(Node))
    pub edges: Vec<String>, // base64(bincode(Edge))
}

impl DeltaSet {
    pub fn encode_nodes(nodes: &[Node]) -> anyhow::Result<Vec<String>> {
        nodes
            .iter()
            .map(|n| Ok(STANDARD.encode(bincode::serialize(n).context("serialize node")?)))
            .collect()
    }

    pub fn encode_edges(edges: &[Edge]) -> anyhow::Result<Vec<String>> {
        edges
            .iter()
            .map(|e| Ok(STANDARD.encode(bincode::serialize(e).context("serialize edge")?)))
            .collect()
    }

    pub fn decode_nodes(&self) -> anyhow::Result<Vec<Node>> {
        self.nodes
            .iter()
            .map(|s| {
                let bytes = STANDARD.decode(s).context("base64 decode node")?;
                bincode::deserialize(&bytes).context("deserialize node")
            })
            .collect()
    }

    pub fn decode_edges(&self) -> anyhow::Result<Vec<Edge>> {
        self.edges
            .iter()
            .map(|s| {
                let bytes = STANDARD.decode(s).context("base64 decode edge")?;
                bincode::deserialize(&bytes).context("deserialize edge")
            })
            .collect()
    }
}

// ─── export_delta ─────────────────────────────────────────────────────────────

/// Export a delta set containing all items created since `since`.
/// If `since` is None, export everything.
pub fn export_delta(db: &Database, since: Option<&VectorClock>) -> anyhow::Result<DeltaSet> {
    let local_vc = VectorClock::from_db(db)?;

    let (nodes, edges) = match since {
        None => {
            let nodes = storage::read_all_nodes(db)?;
            let edges = storage::read_all_edges(db)?;
            (nodes, edges)
        }
        Some(since_vc) => {
            // For each pubkey in the local vc, collect seq entries after since_vc[pubkey].
            let raw_vc = storage::read_vector_clock(db)?;
            let mut node_ids: Vec<NodeId> = Vec::new();
            let mut edge_ids: Vec<NodeId> = Vec::new();

            for (pubkey_bytes, _local_seq) in &raw_vc {
                let pubkey_hex = hex::encode(pubkey_bytes);
                let after = since_vc.get(&pubkey_hex);
                let entries = storage::read_seq_entries_after(db, pubkey_bytes, after)?;
                for (is_node, id) in entries {
                    if is_node {
                        node_ids.push(id);
                    } else {
                        edge_ids.push(id);
                    }
                }
            }

            let mut nodes = Vec::new();
            for id in node_ids {
                if let Some(n) = storage::read_node(db, &id)? {
                    nodes.push(n);
                }
            }
            let mut edges = Vec::new();
            for id in edge_ids {
                if let Some(e) = storage::read_edge(db, &id)? {
                    edges.push(e);
                }
            }
            (nodes, edges)
        }
    };

    Ok(DeltaSet {
        vector_clock: local_vc,
        nodes: DeltaSet::encode_nodes(&nodes)?,
        edges: DeltaSet::encode_edges(&edges)?,
    })
}

// ─── merge_delta ─────────────────────────────────────────────────────────────

pub fn merge_delta(db: &Database, delta: &DeltaSet) -> anyhow::Result<MergeReport> {
    let mut report = MergeReport::default();

    // Pass 1: nodes
    let nodes = delta.decode_nodes().context("decode delta nodes")?;
    for node in &nodes {
        if let Err(_) = node.verify() {
            report.sig_failures += 1;
            continue;
        }
        let id = node.id();
        if storage::read_node(db, &id)?.is_some() {
            report.nodes_skipped += 1;
            continue;
        }
        let txn = db.begin_write().context("begin write for node merge")?;
        storage::write_node_in_tx(&txn, node)?;
        txn.commit().context("commit node merge")?;
        report.nodes_added += 1;
    }

    // Pass 2: edges
    let edges = delta.decode_edges().context("decode delta edges")?;
    for edge in &edges {
        if let Err(_) = edge.verify() {
            report.sig_failures += 1;
            continue;
        }
        let policy = policy_for(&edge.edge_type);
        apply_edge_policy(db, edge, policy, &mut report)?;
    }

    // Update local vector clock to component-wise max.
    let mut local_vc = storage::read_vector_clock(db)?;
    for (pubkey_hex, &delta_seq) in &delta.vector_clock.0 {
        if let Ok(pubkey_bytes) = hex::decode(pubkey_hex) {
            if let Ok(pubkey_arr) = pubkey_bytes.try_into() as Result<[u8; 32], _> {
                let entry = local_vc.entry(pubkey_arr).or_insert(0);
                if delta_seq > *entry {
                    *entry = delta_seq;
                }
            }
        }
    }
    storage::write_vector_clock(db, &local_vc)?;

    Ok(report)
}
