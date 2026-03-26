use anyhow::anyhow;
use redb::Database;

use crate::storage;
use crate::types::{Edge, EdgeType, MergePolicy};

#[derive(Default)]
pub struct MergeReport {
    pub nodes_added:    usize,
    pub nodes_skipped:  usize,
    pub edges_added:    usize,
    pub edges_replaced: usize,
    pub edges_skipped:  usize,
    pub sig_failures:   usize,
}

/// Return the merge policy for a given edge type.
pub fn policy_for(et: &EdgeType) -> MergePolicy {
    match et {
        EdgeType::Cites
        | EdgeType::DerivesFrom
        | EdgeType::HasEmbedding
        | EdgeType::SignedBy
        | EdgeType::ComputeWith
        | EdgeType::InferWith => MergePolicy::GrowOnlySet,

        EdgeType::PartOf | EdgeType::Supersedes | EdgeType::Delegates => MergePolicy::LastWriteWins,

        EdgeType::Annotates | EdgeType::Custom(_) => MergePolicy::MultiValue,
    }
}

/// Apply the merge policy for a single incoming edge.
pub fn apply_edge_policy(
    db: &Database,
    incoming: &Edge,
    policy: MergePolicy,
    report: &mut MergeReport,
) -> anyhow::Result<()> {
    match policy {
        MergePolicy::GrowOnlySet | MergePolicy::MultiValue => {
            // Content-addressed: if the edge id already exists the content is identical.
            if storage::read_edge(db, &incoming.id())?.is_some() {
                report.edges_skipped += 1;
                return Ok(());
            }
            let txn = db.begin_write()?;
            storage::write_edge_in_tx(&txn, incoming)?;
            txn.commit()?;
            report.edges_added += 1;
        }

        MergePolicy::LastWriteWins => {
            // Gather all existing edges of the same (source, edge_type) pair.
            let mut candidates =
                storage::read_edges_by_source(db, &incoming.source, &incoming.edge_type)?;

            // If incoming is already present among them, it's idempotent.
            let already_present = candidates.iter().any(|e| e.id() == incoming.id());

            // Add incoming to the competition pool (even if already present — sort is stable).
            if !already_present {
                candidates.push(incoming.clone());
            }

            // Sort: most-recent first; ties broken by edge id bytes ascending (deterministic).
            candidates.sort_by(|a, b| {
                b.created_at
                    .cmp(&a.created_at)
                    .then_with(|| a.id().0.cmp(&b.id().0))
            });

            let winner = &candidates[0];

            if already_present {
                // Incoming is already in the graph. If it's not the winner, nothing to do.
                // If it is the winner, the graph is already correct.
                report.edges_skipped += 1;
                return Ok(());
            }

            if winner.id() != incoming.id() {
                // Incoming loses to an existing edge — no write needed.
                report.edges_skipped += 1;
                return Ok(());
            }

            // Incoming wins. Write it and delete all losers in one transaction.
            let losers: Vec<Edge> = candidates[1..].to_vec();
            let txn = db.begin_write()?;
            storage::write_edge_in_tx(&txn, incoming)?;
            for loser in &losers {
                storage::delete_edge_in_tx(&txn, loser)?;
            }
            txn.commit()?;
            report.edges_added += 1;
            report.edges_replaced += losers.len();
        }

        MergePolicy::AutomergeCRDT => {
            return Err(anyhow!("AutomergeCRDT not yet implemented (Phase 4)"));
        }
    }

    Ok(())
}
