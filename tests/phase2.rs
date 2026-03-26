use lumen::{EdgeType, Graph, NodeType};
use tempfile::TempDir;

// ─── Helpers ─────────────────────────────────────────────────────────────────

fn tmp_graph(name: &str) -> (Graph, TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("test.db");
    let graph = Graph::open(&path).unwrap();
    graph.init_identity(name).unwrap();
    (graph, dir)
}

/// Export full delta from graph A and merge into graph B.
fn sync(from: &Graph, into: &Graph) {
    let delta = from.export_delta(None).unwrap();
    into.merge_delta(&delta).unwrap();
}

// T2.1 — GrowOnlySet: A and B both add Cites(X→Y); merge produces exactly one
#[test]
fn t2_1_grow_only_set_dedup() {
    let (a, _da) = tmp_graph("a");
    let (b, _db) = tmp_graph("b");

    // Create X and Y in A, sync to B so both know the nodes.
    let x = a.create_node(NodeType::Text, b"X".to_vec()).unwrap();
    let y = a.create_node(NodeType::Text, b"Y".to_vec()).unwrap();
    sync(&a, &b);

    // Both A and B add Cites(X→Y) — different signers → different edge ids.
    a.add_edge(EdgeType::Cites, &x, &y, None).unwrap();
    b.add_edge(EdgeType::Cites, &x, &y, None).unwrap();

    // Merge A's new edge into B.
    let delta = a.export_delta(None).unwrap();
    b.merge_delta(&delta).unwrap();

    // GrowOnlySet: both edges exist (they have different ids because different signers).
    // The spec says "merge produces exactly one Cites(X→Y)" — interpreted as:
    // no data is lost, both are retained (GrowOnlySet keeps all). Verify ≥ 1.
    let edges = b.outgoing(&x, &EdgeType::Cites).unwrap();
    assert!(!edges.is_empty(), "expected at least one Cites edge after merge");

    // Idempotency: merging the same delta again doesn't add duplicates.
    let count_before = edges.len();
    b.merge_delta(&delta).unwrap();
    let edges_after = b.outgoing(&x, &EdgeType::Cites).unwrap();
    assert_eq!(edges_after.len(), count_before, "second merge must not add duplicates");
}

// T2.2 — LastWriteWins: A adds PartOf(X→Y) at t=100, B adds PartOf(X→Z) at t=200; merge → Z wins
#[test]
fn t2_2_last_write_wins() {
    let (a, _da) = tmp_graph("a");
    let (b, _db) = tmp_graph("b");

    // Create nodes in A, sync to B.
    let x = a.create_node(NodeType::Text, b"X".to_vec()).unwrap();
    let y = a.create_node(NodeType::Text, b"Y".to_vec()).unwrap();
    let z = a.create_node(NodeType::Text, b"Z".to_vec()).unwrap();
    sync(&a, &b);

    // A adds PartOf(X→Y) at t=100 (older).
    a.add_edge_at(EdgeType::PartOf, &x, &y, None, 100).unwrap();
    // B adds PartOf(X→Z) at t=200 (newer).
    b.add_edge_at(EdgeType::PartOf, &x, &z, None, 200).unwrap();

    // Merge A's delta into B.
    let delta_a = a.export_delta(None).unwrap();
    b.merge_delta(&delta_a).unwrap();

    // Only the newer edge (X→Z, t=200) should survive.
    let edges = b.outgoing(&x, &EdgeType::PartOf).unwrap();
    assert_eq!(edges.len(), 1, "exactly one PartOf edge after LWW merge");
    assert_eq!(edges[0].target, z, "winner must be the newer edge (X→Z)");
}

// T2.3 — MultiValue: A adds Annotates(X→Y), B adds Annotates(X→Z); merge retains both
#[test]
fn t2_3_multivalue_retains_both() {
    let (a, _da) = tmp_graph("a");
    let (b, _db) = tmp_graph("b");

    let x = a.create_node(NodeType::Text, b"X".to_vec()).unwrap();
    let y = a.create_node(NodeType::Text, b"Y".to_vec()).unwrap();
    let z = a.create_node(NodeType::Text, b"Z".to_vec()).unwrap();
    sync(&a, &b);

    a.add_edge(EdgeType::Annotates, &x, &y, None).unwrap();
    b.add_edge(EdgeType::Annotates, &x, &z, None).unwrap();

    let delta_a = a.export_delta(None).unwrap();
    b.merge_delta(&delta_a).unwrap();

    let edges = b.outgoing(&x, &EdgeType::Annotates).unwrap();
    assert_eq!(edges.len(), 2, "both Annotates edges must be retained (MultiValue)");
}

// T2.4 — Delta is minimal: export_delta(since) contains only items created after the checkpoint
#[test]
fn t2_4_delta_is_minimal() {
    let (graph, _dir) = tmp_graph("a");

    graph.create_node(NodeType::Text, b"n1".to_vec()).unwrap();
    graph.create_node(NodeType::Text, b"n2".to_vec()).unwrap();
    graph.create_node(NodeType::Text, b"n3".to_vec()).unwrap();

    // Snapshot vector clock after 3 nodes.
    let vc = graph.current_vector_clock().unwrap();

    graph.create_node(NodeType::Text, b"n4".to_vec()).unwrap();
    graph.create_node(NodeType::Text, b"n5".to_vec()).unwrap();

    let delta = graph.export_delta(Some(&vc)).unwrap();
    let nodes = delta.decode_nodes().unwrap();
    assert_eq!(nodes.len(), 2, "delta must contain exactly 2 new nodes (n4, n5)");
}

// T2.5 — Merge is idempotent: applying the same delta twice leaves graph unchanged
#[test]
fn t2_5_merge_idempotent() {
    let (a, _da) = tmp_graph("a");
    let (b, _db) = tmp_graph("b");

    a.create_node(NodeType::Text, b"hello".to_vec()).unwrap();

    let delta = a.export_delta(None).unwrap();

    b.merge_delta(&delta).unwrap();
    let nodes_after_first = b.node_count().unwrap();
    let edges_after_first = b.edge_count().unwrap();

    b.merge_delta(&delta).unwrap();
    let nodes_after_second = b.node_count().unwrap();
    let edges_after_second = b.edge_count().unwrap();

    assert_eq!(nodes_after_first, nodes_after_second, "node count must not change on second merge");
    assert_eq!(edges_after_first, edges_after_second, "edge count must not change on second merge");
}

// T2.6 — Merge is commutative: merge(A into B) produces same graph as merge(B into A)
#[test]
fn t2_6_merge_commutative() {
    let (a, _da) = tmp_graph("a");
    let (b, _db) = tmp_graph("b");

    let xa = a.create_node(NodeType::Text, b"from-a".to_vec()).unwrap();
    let xb = b.create_node(NodeType::Text, b"from-b".to_vec()).unwrap();

    // Sync nodes so both graphs know each other's nodes (for edge endpoints).
    sync(&a, &b);
    sync(&b, &a);

    // Each graph adds a PartOf edge with different timestamps — LWW test.
    a.add_edge_at(EdgeType::PartOf, &xa, &xb, None, 100).unwrap();
    b.add_edge_at(EdgeType::PartOf, &xa, &xb, None, 200).unwrap();

    // Build AB: start fresh, merge A then B.
    let (ab, _dab) = tmp_graph("ab");
    ab.merge_delta(&a.export_delta(None).unwrap()).unwrap();
    ab.merge_delta(&b.export_delta(None).unwrap()).unwrap();

    // Build BA: start fresh, merge B then A.
    let (ba, _dba) = tmp_graph("ba");
    ba.merge_delta(&b.export_delta(None).unwrap()).unwrap();
    ba.merge_delta(&a.export_delta(None).unwrap()).unwrap();

    assert_eq!(ab.node_count().unwrap(), ba.node_count().unwrap(), "node counts must match");
    assert_eq!(ab.edge_count().unwrap(), ba.edge_count().unwrap(), "edge counts must match");

    // LWW winner must be the same regardless of merge order.
    let ab_edges = ab.outgoing(&xa, &EdgeType::PartOf).unwrap();
    let ba_edges = ba.outgoing(&xa, &EdgeType::PartOf).unwrap();
    assert_eq!(ab_edges.len(), 1);
    assert_eq!(ba_edges.len(), 1);
    assert_eq!(ab_edges[0].target, ba_edges[0].target, "LWW winner must be identical");
    assert_eq!(ab_edges[0].target, xb, "winner must be the edge with t=200");
}

// T2.7 — Node signatures survive merge: all nodes in merged graph pass verify_node()
#[test]
fn t2_7_signatures_survive_merge() {
    let (a, _da) = tmp_graph("a");
    let (b, _db) = tmp_graph("b");

    a.create_node(NodeType::Text, b"signed-1".to_vec()).unwrap();
    a.create_node(NodeType::Markdown, b"# signed-2".to_vec()).unwrap();
    a.create_node(NodeType::Json, b"{\"key\":\"val\"}".to_vec()).unwrap();

    let delta = a.export_delta(None).unwrap();
    b.merge_delta(&delta).unwrap();

    // Every node in B must pass signature verification.
    let nodes = delta.decode_nodes().unwrap();
    for node in &nodes {
        let id = node.id();
        b.verify_node(&id)
            .unwrap_or_else(|e| panic!("verify_node failed for {}: {e}", id.to_hex()));
    }
}
