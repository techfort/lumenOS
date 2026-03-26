pub mod crdt;
pub mod identity;
pub mod merge_policies;
pub mod storage;
pub mod types;

use std::collections::HashSet;
use std::collections::VecDeque;
use std::path::Path;

use anyhow::{anyhow, Context};
use redb::Database;

pub use crdt::{DeltaSet, VectorClock};
pub use merge_policies::MergeReport;
pub use types::{
    Edge, EdgeType, IdentityRecord, LumenError, MergePolicy, Node, NodeId, NodeType,
};

// ─── Graph ────────────────────────────────────────────────────────────────────

pub struct Graph {
    db: Database,
}

impl Graph {
    /// Open or create a graph database at the given path.
    pub fn open(path: &Path) -> anyhow::Result<Self> {
        let db = Database::create(path).context("open/create redb database")?;
        storage::ensure_tables(&db)?;
        Ok(Graph { db })
    }

    /// Initialize a new identity. Errors if one already exists.
    pub fn init_identity(&self, name: &str) -> anyhow::Result<IdentityRecord> {
        if storage::read_identity(&self.db)?.is_some() {
            return Err(anyhow!("identity already initialised — use `lumen status` to view it"));
        }
        let record = identity::generate_identity(name);
        storage::write_identity(&self.db, &record)?;
        Ok(record)
    }

    /// Return the current identity.
    pub fn identity(&self) -> anyhow::Result<IdentityRecord> {
        storage::read_identity(&self.db)?
            .ok_or_else(|| anyhow!("no identity found — run `lumen init` first"))
    }

    // ─── Node operations ──────────────────────────────────────────────────────

    pub fn create_node(&self, node_type: NodeType, payload: Vec<u8>) -> anyhow::Result<NodeId> {
        let record = self.identity()?;
        let created_at = identity::now_secs();
        let mut node = Node {
            node_type,
            payload,
            created_at,
            created_by: record.public_key,
            signature: vec![0u8; 64],
        };
        node.signature = identity::sign(&record, &node.canonical_bytes())?;
        storage::write_node(&self.db, &node)
    }

    pub fn get_node(&self, id: &NodeId) -> anyhow::Result<Option<Node>> {
        storage::read_node(&self.db, id)
    }

    pub fn verify_node(&self, id: &NodeId) -> anyhow::Result<()> {
        let node = storage::read_node(&self.db, id)?
            .ok_or_else(|| LumenError::NodeNotFound(id.to_hex()))?;
        node.verify().map_err(|_| LumenError::SignatureInvalid(id.to_hex()).into())
    }

    // ─── Edge operations ──────────────────────────────────────────────────────

    pub fn add_edge(
        &self,
        edge_type: EdgeType,
        source: &NodeId,
        target: &NodeId,
        metadata: Option<serde_json::Value>,
    ) -> anyhow::Result<NodeId> {
        self.add_edge_at(edge_type, source, target, metadata, identity::now_secs())
    }

    /// Like `add_edge` but with an explicit timestamp — useful for tests and merge.
    pub fn add_edge_at(
        &self,
        edge_type: EdgeType,
        source: &NodeId,
        target: &NodeId,
        metadata: Option<serde_json::Value>,
        created_at: u64,
    ) -> anyhow::Result<NodeId> {
        if storage::read_node(&self.db, source)?.is_none() {
            return Err(anyhow!("source node {} not found", source.to_hex()));
        }
        if storage::read_node(&self.db, target)?.is_none() {
            return Err(anyhow!("target node {} not found", target.to_hex()));
        }

        let record = self.identity()?;
        let mut edge = Edge {
            edge_type,
            source: *source,
            target: *target,
            created_at,
            created_by: record.public_key,
            signature: vec![0u8; 64],
            metadata,
        };
        edge.signature = identity::sign(&record, &edge.canonical_bytes())?;
        storage::write_edge(&self.db, &edge)
    }

    pub fn outgoing(&self, source: &NodeId, edge_type: &EdgeType) -> anyhow::Result<Vec<Edge>> {
        storage::read_edges_by_source(&self.db, source, edge_type)
    }

    pub fn incoming(&self, target: &NodeId, edge_type: &EdgeType) -> anyhow::Result<Vec<Edge>> {
        storage::read_edges_by_target(&self.db, target, edge_type)
    }

    // ─── Traversal ────────────────────────────────────────────────────────────

    pub fn traverse_bfs(
        &self,
        start: &NodeId,
        follow: &[EdgeType],
        max_depth: usize,
    ) -> anyhow::Result<Vec<(usize, NodeId)>> {
        let mut visited: HashSet<[u8; 32]> = HashSet::new();
        let mut queue: VecDeque<(usize, NodeId)> = VecDeque::new();
        let mut result: Vec<(usize, NodeId)> = Vec::new();

        visited.insert(start.0);
        queue.push_back((0, *start));

        while let Some((depth, current)) = queue.pop_front() {
            result.push((depth, current));
            if depth >= max_depth {
                continue;
            }
            for et in follow {
                for edge in storage::read_edges_by_source(&self.db, &current, et)? {
                    if visited.insert(edge.target.0) {
                        queue.push_back((depth + 1, edge.target));
                    }
                }
            }
        }
        Ok(result)
    }

    // ─── CRDT merge (Phase 2) ─────────────────────────────────────────────────

    pub fn export_delta(&self, since: Option<&VectorClock>) -> anyhow::Result<DeltaSet> {
        crdt::export_delta(&self.db, since)
    }

    pub fn merge_delta(&self, delta: &DeltaSet) -> anyhow::Result<MergeReport> {
        crdt::merge_delta(&self.db, delta)
    }

    pub fn current_vector_clock(&self) -> anyhow::Result<VectorClock> {
        VectorClock::from_db(&self.db)
    }

    // ─── Compute (stub — Phase 3) ─────────────────────────────────────────────

    pub fn execute_compute(&self, _source: &NodeId, _function: &NodeId) -> anyhow::Result<NodeId> {
        Err(anyhow!("compute edges not yet implemented (Phase 3)"))
    }

    // ─── Semantic search (stub — Phase 2+) ────────────────────────────────────

    pub fn nearest(&self, _query: &[f32], _k: usize) -> anyhow::Result<Vec<(NodeId, f32)>> {
        Err(anyhow!("vector search not yet implemented (Phase 2)"))
    }

    // ─── Status helpers ───────────────────────────────────────────────────────

    pub fn node_count(&self) -> anyhow::Result<u64> {
        storage::node_count(&self.db)
    }

    pub fn edge_count(&self) -> anyhow::Result<u64> {
        storage::edge_count(&self.db)
    }
}
