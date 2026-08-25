//! Narrow repository traits, each implemented on [`crate::StreamitStorage`].
//! Deliberately not one god trait — see PHASE1_DESIGN.md.

pub mod device;
pub mod library;
pub mod linked_account;
pub mod media_file;
pub mod media_item;
pub mod metadata_candidate;
pub mod metadata_source;
pub mod network_settings;
pub mod playback_session;
pub mod plugin;
pub mod rom;
pub mod scan_job;
pub mod server_identity;
pub mod settings;
pub mod skip_segment;
pub mod streaming_settings;
pub mod trickplay_sprite;
pub mod user;
pub mod watch_state;

pub use device::{DeviceRegistration, DeviceRepository};
pub use library::LibraryRepository;
pub use linked_account::{LinkedAccountRepository, LinkedAccountUpsert};
pub use media_file::{MediaFileRepository, MediaFileSeed};
pub use media_item::{MediaItemRepository, MediaItemSeed};
pub use metadata_candidate::MetadataCandidateRepository;
pub use metadata_source::MetadataSourceRepository;
pub use network_settings::{NetworkOverrides, NetworkSettingsRepository};
pub use playback_session::PlaybackSessionRepository;
pub use plugin::{PluginRegistration, PluginRepository};
pub use rom::{RomIdentitySeed, RomRecord, RomRepository};
pub use scan_job::ScanJobRepository;
pub use server_identity::ServerIdentityRepository;
pub use settings::SettingsRepository;
pub use skip_segment::SkipSegmentRepository;
pub use streaming_settings::StreamingSettingsRepository;
pub use trickplay_sprite::TrickplaySpriteRepository;
pub use user::UserRepository;
pub use watch_state::WatchStateRepository;
