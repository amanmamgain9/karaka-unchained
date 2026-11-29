//! Where dsh's CLI keeps its files, and the environment it launches with.
//! (dsh: `@deepseek-ai/dsh-home-paths`, `@deepseek-ai/dsh-launch-environment`,
//! and the layered `.env` loading in `@deepseek-ai/dsh-app-boot`.)
//!
//! A run's environment is three layers, highest first: the inherited process
//! environment, the invoking directory's `.env`, and the harness home's
//! `.env`. dsh's CLI reads both files when it starts a profile, refuses one
//! that sets a variable only the launcher may set (`PATH`, `DSH_*`, a
//! proxy outside the home's file, and the rest), and copies the files'
//! values into the process environment without replacing an inherited one.
//! The snapshot keeps which layer gave each value, for the credential
//! provider that reports it.
//!
//! Karaka's TypeScript CLI runs dsh's CLI with `DSH_HOME` set to
//! `KARAKA_HOME`, or `<project>/.karaka`; the Rust binary reads `DSH_HOME`
//! as dsh does.

mod dotenv;
mod home;
mod layered;

pub use dotenv::parse_env;
pub use home::{
    AGENTS_HOME_ENV, DSH_HOME_ENV, absolute, expand_home, join, resolve_agents_home,
    resolve_dsh_home,
};
pub use layered::{Entry, LaunchEnvironment, LaunchError, Source, load_layered};
