// Application entry points and protocol adapters.
pub mod api;
pub mod desktop;
mod jobs;
mod langfuse;
pub mod otlp;
mod workspace;
mod workspace_api;

// Feature modules own their use cases and domain-specific store operations.
pub mod agents;
mod annotation;
mod batch_actions;
mod comments;
mod dashboard;
mod datasets;
mod evaluation;
mod experiments;
mod exports;
mod gateway;
mod harbor;
mod media;
mod monitors;
mod notifications;
mod observability;
mod playground;
pub mod plugins;
mod projects;
mod prompts;
pub mod providers;
mod recap;
mod scores;
mod skills;
pub mod topics;
mod versions;

// Shared data and storage primitives.
mod migrations;
pub mod model;
pub mod resources;
mod shared;
pub mod store;
