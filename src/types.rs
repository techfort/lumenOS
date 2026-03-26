use anyhow::anyhow;

// ─── NodeId ──────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct NodeId(pub [u8; 32]);

impl NodeId {
    pub fn from_payload(payload: &[u8]) -> Self {
        NodeId(*blake3::hash(payload).as_bytes())
    }

    pub fn to_hex(&self) -> String {
        hex::encode(self.0)
    }

    pub fn from_hex(s: &str) -> anyhow::Result<Self> {
        let bytes = hex::decode(s)?;
        Ok(NodeId(bytes.try_into().map_err(|_| anyhow!("bad NodeId length"))?))
    }
}

// ─── NodeType ────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq)]
pub enum NodeType {
    // Data nodes
    Text,
    Markdown,
    Json,
    Binary,
    Embedding,

    // Compute nodes
    WasmFunction,
    LlmPrompt,

    // Meta nodes
    Identity,
    EdgeSchema,
    Tombstone,
}

// ─── Node ─────────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Node {
    pub node_type:  NodeType,
    pub payload:    Vec<u8>,
    pub created_at: u64,
    pub created_by: [u8; 32],  // Ed25519 public key
    pub signature:  Vec<u8>,   // Ed25519 signature (64 bytes; Vec avoids serde array limit)
}

impl Node {
    /// Deterministic bytes that are hashed and signed (excludes signature field).
    pub fn canonical_bytes(&self) -> Vec<u8> {
        let mut buf = Vec::new();
        buf.extend_from_slice(&bincode::serialize(&self.node_type).unwrap());
        buf.extend_from_slice(&self.payload);
        buf.extend_from_slice(&self.created_at.to_le_bytes());
        buf.extend_from_slice(&self.created_by);
        buf
    }

    pub fn id(&self) -> NodeId {
        NodeId::from_payload(&self.canonical_bytes())
    }

    pub fn verify(&self) -> anyhow::Result<()> {
        use ed25519_dalek::{Signature, Verifier, VerifyingKey};
        let vk = VerifyingKey::from_bytes(&self.created_by)
            .map_err(|e| anyhow!("invalid public key: {e}"))?;
        let sig_bytes: &[u8; 64] = self.signature.as_slice().try_into()
            .map_err(|_| anyhow!("signature has wrong length: {}", self.signature.len()))?;
        let sig = Signature::from_bytes(sig_bytes);
        vk.verify(&self.canonical_bytes(), &sig)
            .map_err(|e| anyhow!("signature invalid: {e}"))
    }
}

// ─── EdgeType ────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum EdgeType {
    Cites,
    DerivesFrom,
    PartOf,
    Annotates,
    Supersedes,
    HasEmbedding,
    ComputeWith,
    InferWith,
    SignedBy,
    Delegates,
    Custom(String),
}

impl EdgeType {
    /// Deterministic single-byte tag for use in composite storage keys.
    pub fn tag_byte(&self) -> u8 {
        match self {
            EdgeType::Cites        => 0,
            EdgeType::DerivesFrom  => 1,
            EdgeType::PartOf       => 2,
            EdgeType::Annotates    => 3,
            EdgeType::Supersedes   => 4,
            EdgeType::HasEmbedding => 5,
            EdgeType::ComputeWith  => 6,
            EdgeType::InferWith    => 7,
            EdgeType::SignedBy     => 8,
            EdgeType::Delegates    => 9,
            EdgeType::Custom(_)    => 255,
        }
    }

    pub fn from_str(s: &str) -> Self {
        match s {
            "cites"         => EdgeType::Cites,
            "derives-from"  => EdgeType::DerivesFrom,
            "part-of"       => EdgeType::PartOf,
            "annotates"     => EdgeType::Annotates,
            "supersedes"    => EdgeType::Supersedes,
            "has-embedding" => EdgeType::HasEmbedding,
            "compute-with"  => EdgeType::ComputeWith,
            "infer-with"    => EdgeType::InferWith,
            "signed-by"     => EdgeType::SignedBy,
            "delegates"     => EdgeType::Delegates,
            other           => EdgeType::Custom(other.to_string()),
        }
    }
}

// ─── MergePolicy ─────────────────────────────────────────────────────────────

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub enum MergePolicy {
    GrowOnlySet,
    LastWriteWins,
    MultiValue,
    AutomergeCRDT,
}

// ─── Edge ─────────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Edge {
    pub edge_type:  EdgeType,
    pub source:     NodeId,
    pub target:     NodeId,
    pub created_at: u64,
    pub created_by: [u8; 32],
    pub signature:  Vec<u8>,  // Ed25519 signature (64 bytes; Vec avoids serde array limit)
    pub metadata:   Option<serde_json::Value>,
}

impl Edge {
    pub fn canonical_bytes(&self) -> Vec<u8> {
        let mut buf = Vec::new();
        buf.extend_from_slice(&bincode::serialize(&self.edge_type).unwrap());
        buf.extend_from_slice(&self.source.0);
        buf.extend_from_slice(&self.target.0);
        buf.extend_from_slice(&self.created_at.to_le_bytes());
        buf.extend_from_slice(&self.created_by);
        buf
    }

    pub fn id(&self) -> NodeId {
        NodeId::from_payload(&self.canonical_bytes())
    }

    pub fn verify(&self) -> anyhow::Result<()> {
        use ed25519_dalek::{Signature, Verifier, VerifyingKey};
        let vk = VerifyingKey::from_bytes(&self.created_by)
            .map_err(|e| anyhow!("invalid public key: {e}"))?;
        let sig_bytes: &[u8; 64] = self.signature.as_slice().try_into()
            .map_err(|_| anyhow!("edge signature has wrong length: {}", self.signature.len()))?;
        let sig = Signature::from_bytes(sig_bytes);
        vk.verify(&self.canonical_bytes(), &sig)
            .map_err(|e| anyhow!("edge signature invalid: {e}"))
    }
}

// ─── IdentityRecord ───────────────────────────────────────────────────────────

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct IdentityRecord {
    pub public_key:   [u8; 32],
    pub secret_key:   [u8; 32],
    pub created_at:   u64,
    pub display_name: String,
}

// ─── Error types ──────────────────────────────────────────────────────────────

#[derive(Debug, thiserror::Error)]
pub enum LumenError {
    #[error("signature verification failed for node {0}")]
    SignatureInvalid(String),
    #[error("node not found: {0}")]
    NodeNotFound(String),
    #[error("merge conflict: {0}")]
    MergeConflict(String),
    #[error("compute error: {0}")]
    ComputeError(String),
}
