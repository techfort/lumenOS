use std::path::PathBuf;

use anyhow::{anyhow, Context};
use clap::{Parser, Subcommand};

use lumen::{DeltaSet, EdgeType, Graph, NodeType, VectorClock};

// ─── DB path resolution ───────────────────────────────────────────────────────

fn db_path() -> PathBuf {
    if let Ok(p) = std::env::var("LUMEN_DB") {
        return PathBuf::from(p);
    }
    let home = std::env::var("HOME").unwrap_or_else(|_| ".".to_string());
    PathBuf::from(home).join(".lumen").join("graph.db")
}

fn open_graph() -> anyhow::Result<Graph> {
    let path = db_path();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).context("create ~/.lumen directory")?;
    }
    Graph::open(&path)
}

// ─── CLI structure ────────────────────────────────────────────────────────────

#[derive(Parser)]
#[command(name = "lumen", about = "Persistent content-addressed knowledge graph")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Initialize identity and graph database
    Init {
        #[arg(long, default_value = "default")]
        name: String,
    },

    /// Node operations
    Node {
        #[command(subcommand)]
        action: NodeCommand,
    },

    /// Edge operations
    Edge {
        #[command(subcommand)]
        action: EdgeCommand,
    },

    /// BFS traversal from a node
    Traverse {
        #[arg(long)]
        from: String,
        #[arg(long, value_delimiter = ',')]
        follow: Vec<String>,
        #[arg(long, default_value_t = 10)]
        depth: usize,
    },

    /// Execute a compute edge (Phase 3)
    Compute {
        #[arg(long)]
        source: String,
        #[arg(long, name = "fn")]
        function: String,
    },

    /// Semantic nearest-neighbour search (Phase 2+)
    Search {
        #[arg(long)]
        query: String,
        #[arg(long, default_value_t = 5)]
        k: usize,
    },

    /// Export a delta set (all data, or since a vector clock checkpoint)
    Export {
        /// Hex-encoded VectorClock from a previous `lumen export` (optional)
        #[arg(long)]
        since: Option<String>,
        /// Write JSON to this file instead of stdout
        #[arg(long)]
        output: Option<PathBuf>,
    },

    /// Import and merge a delta file produced by `lumen export`
    Merge {
        #[arg(long = "from")]
        from: PathBuf,
    },

    /// Print graph status
    Status,
}

#[derive(Subcommand)]
enum NodeCommand {
    /// Create a node
    Add {
        #[arg(long = "type")]
        node_type: String,
        #[arg(long)]
        file: Option<PathBuf>,
        #[arg(long)]
        text: Option<String>,
    },
    /// Retrieve a node by id
    Get {
        id: String,
    },
    /// Verify a node's signature
    Verify {
        id: String,
    },
}

#[derive(Subcommand)]
enum EdgeCommand {
    /// Add a typed edge
    Add {
        #[arg(long = "type")]
        edge_type: String,
        #[arg(long)]
        from: String,
        #[arg(long)]
        to: String,
        #[arg(long)]
        meta: Option<String>,
    },
    /// List outgoing edges from a node
    List {
        #[arg(long)]
        from: String,
        #[arg(long = "type")]
        edge_type: Option<String>,
    },
}

// ─── main ─────────────────────────────────────────────────────────────────────

fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();

    match cli.command {
        Command::Init { name } => {
            let graph = open_graph()?;
            let record = graph.init_identity(&name)?;
            println!("Identity initialised.");
            println!("  name:       {}", record.display_name);
            println!("  public key: {}", hex::encode(record.public_key));
        }

        Command::Node { action } => match action {
            NodeCommand::Add { node_type, file, text } => {
                let graph = open_graph()?;

                let nt = parse_node_type(&node_type)?;
                let payload = match (file, text) {
                    (Some(p), _) => std::fs::read(&p)
                        .with_context(|| format!("read file {}", p.display()))?,
                    (_, Some(t)) => t.into_bytes(),
                    (None, None) => {
                        return Err(anyhow!("provide --file or --text"));
                    }
                };

                let id = graph.create_node(nt, payload)?;
                println!("{}", id.to_hex());
            }

            NodeCommand::Get { id } => {
                let graph = open_graph()?;
                let node_id = lumen::NodeId::from_hex(&id)?;
                match graph.get_node(&node_id)? {
                    None => println!("not found"),
                    Some(node) => {
                        println!("id:         {}", node_id.to_hex());
                        println!("type:       {:?}", node.node_type);
                        println!("created_at: {}", node.created_at);
                        println!("created_by: {}", hex::encode(node.created_by));
                        match node.node_type {
                            NodeType::Text | NodeType::Markdown | NodeType::Json
                            | NodeType::LlmPrompt => {
                                println!(
                                    "payload:    {}",
                                    String::from_utf8_lossy(&node.payload)
                                );
                            }
                            _ => {
                                let preview: String = hex::encode(&node.payload)
                                    .chars()
                                    .take(64)
                                    .collect();
                                println!("payload:    {}… ({} bytes)", preview, node.payload.len());
                            }
                        }
                    }
                }
            }

            NodeCommand::Verify { id } => {
                let graph = open_graph()?;
                let node_id = lumen::NodeId::from_hex(&id)?;
                graph.verify_node(&node_id)?;
                println!("OK");
            }
        },

        Command::Edge { action } => match action {
            EdgeCommand::Add { edge_type, from, to, meta } => {
                let graph = open_graph()?;
                let et = EdgeType::from_str(&edge_type);
                let src = lumen::NodeId::from_hex(&from)?;
                let tgt = lumen::NodeId::from_hex(&to)?;
                let metadata = meta
                    .map(|s| serde_json::from_str(&s))
                    .transpose()
                    .context("parse --meta as JSON")?;

                let edge_id = graph.add_edge(et, &src, &tgt, metadata)?;
                println!("{}", edge_id.to_hex());
            }

            EdgeCommand::List { from, edge_type } => {
                let graph = open_graph()?;
                let src = lumen::NodeId::from_hex(&from)?;

                // If no type given, iterate over all known edge types.
                let types: Vec<EdgeType> = match edge_type {
                    Some(s) => vec![EdgeType::from_str(&s)],
                    None => vec![
                        EdgeType::Cites,
                        EdgeType::DerivesFrom,
                        EdgeType::PartOf,
                        EdgeType::Annotates,
                        EdgeType::Supersedes,
                        EdgeType::HasEmbedding,
                        EdgeType::ComputeWith,
                        EdgeType::InferWith,
                        EdgeType::SignedBy,
                        EdgeType::Delegates,
                    ],
                };

                for et in &types {
                    for edge in graph.outgoing(&src, et)? {
                        println!(
                            "{:?}  {}  →  {}",
                            edge.edge_type,
                            edge.source.to_hex(),
                            edge.target.to_hex()
                        );
                    }
                }
            }
        },

        Command::Traverse { from, follow, depth } => {
            let graph = open_graph()?;
            let start = lumen::NodeId::from_hex(&from)?;
            let edge_types: Vec<EdgeType> = follow.iter().map(|s| EdgeType::from_str(s)).collect();

            for (d, id) in graph.traverse_bfs(&start, &edge_types, depth)? {
                let node_type = graph
                    .get_node(&id)?
                    .map(|n| format!("{:?}", n.node_type))
                    .unwrap_or_else(|| "?".to_string());
                println!("{}  {}  {}", d, id.to_hex(), node_type);
            }
        }

        Command::Compute { source, function } => {
            let graph = open_graph()?;
            let src = lumen::NodeId::from_hex(&source)?;
            let fun = lumen::NodeId::from_hex(&function)?;
            let result = graph.execute_compute(&src, &fun)?;
            println!("{}", result.to_hex());
        }

        Command::Search { query: _, k: _ } => {
            println!("Semantic search not yet implemented (Phase 2+).");
        }

        Command::Export { since, output } => {
            let graph = open_graph()?;
            let vc = since.map(|s| VectorClock::from_hex(&s)).transpose()?;
            let delta = graph.export_delta(vc.as_ref())?;
            let json = serde_json::to_string_pretty(&delta).context("serialize delta")?;
            match output {
                Some(path) => std::fs::write(&path, &json)
                    .with_context(|| format!("write delta to {}", path.display()))?,
                None => println!("{}", json),
            }
        }

        Command::Merge { from } => {
            let json = std::fs::read_to_string(&from)
                .with_context(|| format!("read delta file {}", from.display()))?;
            let delta: DeltaSet = serde_json::from_str(&json).context("parse delta JSON")?;
            let graph = open_graph()?;
            let report = graph.merge_delta(&delta)?;
            println!("merge complete");
            println!("  nodes added:    {}", report.nodes_added);
            println!("  nodes skipped:  {}", report.nodes_skipped);
            println!("  edges added:    {}", report.edges_added);
            println!("  edges replaced: {}", report.edges_replaced);
            println!("  edges skipped:  {}", report.edges_skipped);
            println!("  sig failures:   {}", report.sig_failures);
        }

        Command::Status => {
            let graph = open_graph()?;
            match graph.identity() {
                Ok(record) => {
                    println!("identity:   {}", hex::encode(record.public_key));
                    println!("name:       {}", record.display_name);
                }
                Err(_) => println!("identity:   (none — run `lumen init`)"),
            }
            println!("nodes:      {}", graph.node_count()?);
            println!("edges:      {}", graph.edge_count()?);
            let path = db_path();
            if let Ok(meta) = std::fs::metadata(&path) {
                println!("db size:    {} bytes", meta.len());
            }
        }
    }

    Ok(())
}

// ─── Helpers ──────────────────────────────────────────────────────────────────

fn parse_node_type(s: &str) -> anyhow::Result<NodeType> {
    match s {
        "text"     => Ok(NodeType::Text),
        "markdown" => Ok(NodeType::Markdown),
        "json"     => Ok(NodeType::Json),
        "binary"   => Ok(NodeType::Binary),
        "wasm"     => Ok(NodeType::WasmFunction),
        other      => Err(anyhow!("unknown node type: {other}; valid: text, markdown, json, binary, wasm")),
    }
}
