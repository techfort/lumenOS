use std::collections::BTreeMap;

use anyhow::Context;
use redb::{Database, ReadableTable, ReadableTableMetadata, TableDefinition, WriteTransaction};

use crate::types::{Edge, EdgeType, IdentityRecord, Node, NodeId};

// ─── Table definitions ────────────────────────────────────────────────────────

/// nodes: NodeId bytes → bincode(Node)
pub const NODES: TableDefinition<&[u8], &[u8]> = TableDefinition::new("nodes");

/// edges: EdgeId bytes → bincode(Edge)
pub const EDGES: TableDefinition<&[u8], &[u8]> = TableDefinition::new("edges");

/// edges_by_source: [source(32) | edge_tag(1) | edge_id(32)] = 65 bytes → ()
pub const EDGES_BY_SOURCE: TableDefinition<&[u8], ()> = TableDefinition::new("edges_by_source");

/// edges_by_target: [target(32) | edge_tag(1) | edge_id(32)] = 65 bytes → ()
pub const EDGES_BY_TARGET: TableDefinition<&[u8], ()> = TableDefinition::new("edges_by_target");

/// vector_index: NodeId bytes → f32-le bytes  (defined now, populated in Phase 2+)
pub const VECTOR_INDEX: TableDefinition<&[u8], &[u8]> = TableDefinition::new("vector_index");

/// identity: "current" → bincode(IdentityRecord)
pub const IDENTITY: TableDefinition<&str, &[u8]> = TableDefinition::new("identity");

/// vector_clock: pubkey(32) → u64 sequence number (per-identity write counter)
pub const VECTOR_CLOCK: TableDefinition<&[u8], u64> = TableDefinition::new("vector_clock");

/// seq_index: [pubkey(32) | seq_be(8)] (40 bytes) → [tag(1) | id(32)] (33 bytes)
/// tag=0 → Node, tag=1 → Edge
pub const SEQ_INDEX: TableDefinition<&[u8], &[u8]> = TableDefinition::new("seq_index");

// ─── Helpers: composite keys ───────────────────────────────────────────────────

/// 65-byte composite key: anchor(32) | edge_tag(1) | edge_id(32)
pub fn composite_key(anchor: &NodeId, edge_type: &EdgeType, edge_id: &NodeId) -> [u8; 65] {
    let mut key = [0u8; 65];
    key[..32].copy_from_slice(&anchor.0);
    key[32] = edge_type.tag_byte();
    key[33..].copy_from_slice(&edge_id.0);
    key
}

/// 40-byte seq_index key: pubkey(32) | seq_be(8)
fn seq_key(pubkey: &[u8; 32], seq: u64) -> [u8; 40] {
    let mut key = [0u8; 40];
    key[..32].copy_from_slice(pubkey);
    key[32..].copy_from_slice(&seq.to_be_bytes());
    key
}

/// 33-byte seq_index value: tag(1) | id(32)
fn seq_value(is_node: bool, id: &NodeId) -> [u8; 33] {
    let mut v = [0u8; 33];
    v[0] = if is_node { 0 } else { 1 };
    v[1..].copy_from_slice(&id.0);
    v
}

// ─── Initialise all tables ────────────────────────────────────────────────────

pub fn ensure_tables(db: &Database) -> anyhow::Result<()> {
    let write_txn = db.begin_write().context("begin write txn for table init")?;
    {
        write_txn.open_table(NODES).context("open nodes table")?;
        write_txn.open_table(EDGES).context("open edges table")?;
        write_txn.open_table(EDGES_BY_SOURCE).context("open edges_by_source table")?;
        write_txn.open_table(EDGES_BY_TARGET).context("open edges_by_target table")?;
        write_txn.open_table(VECTOR_INDEX).context("open vector_index table")?;
        write_txn.open_table(IDENTITY).context("open identity table")?;
        write_txn.open_table(VECTOR_CLOCK).context("open vector_clock table")?;
        write_txn.open_table(SEQ_INDEX).context("open seq_index table")?;
    }
    write_txn.commit().context("commit table init")?;
    Ok(())
}

// ─── Sequence helpers (private) ────────────────────────────────────────────────

/// Increment and return the new sequence number for `pubkey`.
fn bump_seq(txn: &WriteTransaction, pubkey: &[u8; 32]) -> anyhow::Result<u64> {
    let mut table = txn.open_table(VECTOR_CLOCK).context("open vector_clock")?;
    let current = table
        .get(pubkey.as_slice())
        .context("read seq")?
        .map(|v| v.value())
        .unwrap_or(0);
    let next = current + 1;
    table.insert(pubkey.as_slice(), next).context("bump seq")?;
    Ok(next)
}

/// Write [pubkey|seq_be] → [tag|id] into seq_index.
fn write_seq_entry(
    txn: &WriteTransaction,
    pubkey: &[u8; 32],
    seq: u64,
    is_node: bool,
    id: &NodeId,
) -> anyhow::Result<()> {
    let key = seq_key(pubkey, seq);
    let val = seq_value(is_node, id);
    let mut table = txn.open_table(SEQ_INDEX).context("open seq_index")?;
    table.insert(key.as_slice(), val.as_slice()).context("write seq entry")?;
    Ok(())
}

// ─── Node read/write ──────────────────────────────────────────────────────────

/// Write a node inside an existing write transaction (also bumps seq + writes seq entry).
pub fn write_node_in_tx(txn: &WriteTransaction, node: &Node) -> anyhow::Result<NodeId> {
    let id = node.id();
    let encoded = bincode::serialize(node).context("serialize node")?;

    {
        let mut table = txn.open_table(NODES).context("open nodes")?;
        // Skip if already present (idempotent / merge dedup).
        if table.get(id.0.as_slice()).context("check node exists")?.is_some() {
            return Ok(id);
        }
        table.insert(id.0.as_slice(), encoded.as_slice()).context("insert node")?;
    }

    let seq = bump_seq(txn, &node.created_by)?;
    write_seq_entry(txn, &node.created_by, seq, true, &id)?;
    Ok(id)
}

pub fn write_node(db: &Database, node: &Node) -> anyhow::Result<NodeId> {
    let txn = db.begin_write().context("begin write txn")?;
    let id = write_node_in_tx(&txn, node)?;
    txn.commit().context("commit node write")?;
    Ok(id)
}

pub fn read_node(db: &Database, id: &NodeId) -> anyhow::Result<Option<Node>> {
    let read_txn = db.begin_read().context("begin read txn")?;
    let table = read_txn.open_table(NODES).context("open nodes table")?;
    match table.get(id.0.as_slice()).context("get node")? {
        None => Ok(None),
        Some(v) => {
            let node: Node = bincode::deserialize(v.value()).context("deserialize node")?;
            Ok(Some(node))
        }
    }
}

pub fn read_all_nodes(db: &Database) -> anyhow::Result<Vec<Node>> {
    let read_txn = db.begin_read().context("begin read txn")?;
    let table = read_txn.open_table(NODES).context("open nodes table")?;
    let mut result = Vec::new();
    for entry in table.iter().context("iter nodes")? {
        let (_, v) = entry.context("node entry")?;
        let node: Node = bincode::deserialize(v.value()).context("deserialize node")?;
        result.push(node);
    }
    Ok(result)
}

pub fn node_count(db: &Database) -> anyhow::Result<u64> {
    let read_txn = db.begin_read().context("begin read txn")?;
    let table = read_txn.open_table(NODES).context("open nodes table")?;
    Ok(table.len().context("node table len")?)
}

// ─── Edge read/write ──────────────────────────────────────────────────────────

/// Write an edge inside an existing write transaction (also bumps seq + writes seq entry).
pub fn write_edge_in_tx(txn: &WriteTransaction, edge: &Edge) -> anyhow::Result<NodeId> {
    let edge_id = edge.id();
    let encoded = bincode::serialize(edge).context("serialize edge")?;

    let src_key = composite_key(&edge.source, &edge.edge_type, &edge_id);
    let tgt_key = composite_key(&edge.target, &edge.edge_type, &edge_id);

    {
        let mut edges = txn.open_table(EDGES).context("open edges")?;
        // Skip if already present.
        if edges.get(edge_id.0.as_slice()).context("check edge exists")?.is_some() {
            return Ok(edge_id);
        }
        edges.insert(edge_id.0.as_slice(), encoded.as_slice()).context("insert edge")?;
    }
    {
        let mut by_src = txn.open_table(EDGES_BY_SOURCE).context("open edges_by_source")?;
        by_src.insert(src_key.as_slice(), ()).context("insert edges_by_source")?;
    }
    {
        let mut by_tgt = txn.open_table(EDGES_BY_TARGET).context("open edges_by_target")?;
        by_tgt.insert(tgt_key.as_slice(), ()).context("insert edges_by_target")?;
    }

    let seq = bump_seq(txn, &edge.created_by)?;
    write_seq_entry(txn, &edge.created_by, seq, false, &edge_id)?;
    Ok(edge_id)
}

pub fn write_edge(db: &Database, edge: &Edge) -> anyhow::Result<NodeId> {
    let txn = db.begin_write().context("begin write txn")?;
    let id = write_edge_in_tx(&txn, edge)?;
    txn.commit().context("commit edge write")?;
    Ok(id)
}

pub fn read_edge(db: &Database, id: &NodeId) -> anyhow::Result<Option<Edge>> {
    let read_txn = db.begin_read().context("begin read txn")?;
    let table = read_txn.open_table(EDGES).context("open edges table")?;
    match table.get(id.0.as_slice()).context("get edge")? {
        None => Ok(None),
        Some(v) => {
            let edge: Edge = bincode::deserialize(v.value()).context("deserialize edge")?;
            Ok(Some(edge))
        }
    }
}

pub fn delete_edge_in_tx(txn: &WriteTransaction, edge: &Edge) -> anyhow::Result<()> {
    let edge_id = edge.id();
    let src_key = composite_key(&edge.source, &edge.edge_type, &edge_id);
    let tgt_key = composite_key(&edge.target, &edge.edge_type, &edge_id);

    {
        let mut edges = txn.open_table(EDGES).context("open edges")?;
        edges.remove(edge_id.0.as_slice()).context("remove edge")?;
    }
    {
        let mut by_src = txn.open_table(EDGES_BY_SOURCE).context("open edges_by_source")?;
        by_src.remove(src_key.as_slice()).context("remove edges_by_source")?;
    }
    {
        let mut by_tgt = txn.open_table(EDGES_BY_TARGET).context("open edges_by_target")?;
        by_tgt.remove(tgt_key.as_slice()).context("remove edges_by_target")?;
    }
    Ok(())
}

pub fn read_edges_by_source(
    db: &Database,
    source: &NodeId,
    edge_type: &EdgeType,
) -> anyhow::Result<Vec<Edge>> {
    read_edges_by_anchor(db, source, edge_type, true)
}

pub fn read_edges_by_target(
    db: &Database,
    target: &NodeId,
    edge_type: &EdgeType,
) -> anyhow::Result<Vec<Edge>> {
    read_edges_by_anchor(db, target, edge_type, false)
}

fn read_edges_by_anchor(
    db: &Database,
    anchor: &NodeId,
    edge_type: &EdgeType,
    by_source: bool,
) -> anyhow::Result<Vec<Edge>> {
    let mut prefix = [0u8; 33];
    prefix[..32].copy_from_slice(&anchor.0);
    prefix[32] = edge_type.tag_byte();

    let mut upper = prefix;
    upper[32] = upper[32].saturating_add(1);

    let read_txn = db.begin_read().context("begin read txn")?;

    let index_table = if by_source {
        read_txn.open_table(EDGES_BY_SOURCE).context("open edges_by_source")?
    } else {
        read_txn.open_table(EDGES_BY_TARGET).context("open edges_by_target")?
    };
    let edges_table = read_txn.open_table(EDGES).context("open edges")?;

    let mut results = Vec::new();
    for entry in index_table.range(prefix.as_slice()..upper.as_slice()).context("range scan")? {
        let (k, _) = entry.context("index entry")?;
        let edge_id_bytes: &[u8] = &k.value()[33..];
        if let Some(ev) = edges_table.get(edge_id_bytes).context("get edge")? {
            let edge: Edge = bincode::deserialize(ev.value()).context("deserialize edge")?;
            results.push(edge);
        }
    }
    Ok(results)
}

pub fn read_all_edges(db: &Database) -> anyhow::Result<Vec<Edge>> {
    let read_txn = db.begin_read().context("begin read txn")?;
    let table = read_txn.open_table(EDGES).context("open edges table")?;
    let mut result = Vec::new();
    for entry in table.iter().context("iter edges")? {
        let (_, v) = entry.context("edge entry")?;
        let edge: Edge = bincode::deserialize(v.value()).context("deserialize edge")?;
        result.push(edge);
    }
    Ok(result)
}

pub fn edge_count(db: &Database) -> anyhow::Result<u64> {
    let read_txn = db.begin_read().context("begin read txn")?;
    let table = read_txn.open_table(EDGES).context("open edges table")?;
    Ok(table.len().context("edge table len")?)
}

// ─── Identity read/write ─────────────────────────────────────────────────────

pub fn write_identity(db: &Database, record: &IdentityRecord) -> anyhow::Result<()> {
    let encoded = bincode::serialize(record).context("serialize identity")?;
    let write_txn = db.begin_write().context("begin write txn")?;
    {
        let mut table = write_txn.open_table(IDENTITY).context("open identity table")?;
        table.insert("current", encoded.as_slice()).context("insert identity")?;
    }
    write_txn.commit().context("commit identity write")?;
    Ok(())
}

pub fn read_identity(db: &Database) -> anyhow::Result<Option<IdentityRecord>> {
    let read_txn = db.begin_read().context("begin read txn")?;
    let table = read_txn.open_table(IDENTITY).context("open identity table")?;
    match table.get("current").context("get identity")? {
        None => Ok(None),
        Some(v) => {
            let record: IdentityRecord =
                bincode::deserialize(v.value()).context("deserialize identity")?;
            Ok(Some(record))
        }
    }
}

// ─── VectorClock read/write ───────────────────────────────────────────────────

pub fn read_vector_clock(db: &Database) -> anyhow::Result<BTreeMap<[u8; 32], u64>> {
    let read_txn = db.begin_read().context("begin read txn")?;
    let table = read_txn.open_table(VECTOR_CLOCK).context("open vector_clock")?;
    let mut map = BTreeMap::new();
    for entry in table.iter().context("iter vector_clock")? {
        let (k, v) = entry.context("vc entry")?;
        let key_bytes: [u8; 32] = k.value().try_into().context("bad pubkey length in vc")?;
        map.insert(key_bytes, v.value());
    }
    Ok(map)
}

pub fn write_vector_clock(db: &Database, vc: &BTreeMap<[u8; 32], u64>) -> anyhow::Result<()> {
    let txn = db.begin_write().context("begin write txn")?;
    {
        let mut table = txn.open_table(VECTOR_CLOCK).context("open vector_clock")?;
        for (pubkey, seq) in vc {
            table.insert(pubkey.as_slice(), *seq).context("write vc entry")?;
        }
    }
    txn.commit().context("commit vc write")?;
    Ok(())
}

// ─── Seq index read ────────────────────────────────────────────────────────────

/// Return all (is_node, NodeId) entries for `pubkey` with seq > `after_seq`.
pub fn read_seq_entries_after(
    db: &Database,
    pubkey: &[u8; 32],
    after_seq: u64,
) -> anyhow::Result<Vec<(bool, NodeId)>> {
    let lower = seq_key(pubkey, after_seq + 1);
    // Upper bound: same pubkey, max seq (all-0xFF bytes for the seq portion).
    let mut upper = [0u8; 40];
    upper[..32].copy_from_slice(pubkey);
    upper[32..].fill(0xFF);

    let read_txn = db.begin_read().context("begin read txn")?;
    let table = read_txn.open_table(SEQ_INDEX).context("open seq_index")?;

    let mut results = Vec::new();
    for entry in table.range(lower.as_slice()..=upper.as_slice()).context("seq range scan")? {
        let (_, v) = entry.context("seq entry")?;
        let val = v.value();
        let is_node = val[0] == 0;
        let id_bytes: [u8; 32] = val[1..].try_into().context("bad id in seq entry")?;
        results.push((is_node, NodeId(id_bytes)));
    }
    Ok(results)
}
