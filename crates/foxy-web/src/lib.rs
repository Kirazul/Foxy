//! Foxy's web engine, in plain Rust with no new dependencies: a DevTools (CDP) client of its own over a
//! WebSocket on 127.0.0.1, for a browser Foxy starts himself (Edge with its own profile). Pages are read as a
//! compact table of the accessibility tree with stable ids (in one pipelined round of calls), and actions by id
//! are exact and checked in the page.

mod b64;
pub mod browser;
pub mod cdp;
pub mod dom;
mod js;
pub mod page;
pub mod snap;
mod sha1;
mod ws;

pub use browser::Browser;
pub use page::{Page, Snapshot};

