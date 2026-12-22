//! `tagdrive-testkit` — test harness, deterministic data and a mock OpenID Connect provider.

pub mod data;
pub mod harness;
pub mod mock_idp;

pub use data::{DataGen, DEFAULT_SEED};
pub use harness::{free_local_addr, temp_dir, ServerProcess, ServerProcessBuilder, TempDir};
pub use mock_idp::{pkce_s256, MockIdp, MockIdpConfig, MockUser, Tamper};
