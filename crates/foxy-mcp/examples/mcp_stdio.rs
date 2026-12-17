//! Foxy's MCP server on stdio, for testing with any MCP client:
//! `cargo run -p foxy-mcp --example mcp_stdio` (set FOXY_READ_ONLY=1 to look without acting).

fn main() -> anyhow::Result<()> {
    foxy_mcp::serve_stdio()
}
