pub mod chunker;
pub mod robots;

#[cfg(feature = "web")]
pub mod fetcher;
#[cfg(feature = "web")]
pub mod github;
#[cfg(feature = "web")]
pub mod parser;
#[cfg(feature = "web")]
pub mod pipeline;
#[cfg(feature = "web")]
pub mod text;
#[cfg(feature = "web")]
pub mod web_search;
