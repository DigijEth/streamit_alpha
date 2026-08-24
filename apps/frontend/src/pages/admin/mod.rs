//! `/admin/*` — libraries, API/provider management, users. `is_admin` only. One
//! file per sub-area plus the shared layout/nav shell, per
//! `docs/FRONTEND_DESIGN.md`'s admin bullet under "Routing".

mod api_management;
mod devices;
mod layout;
mod libraries;
mod linked_accounts;
mod overview;
mod plugins;
mod streaming;
mod users;

pub use api_management::AdminApiManagementPage;
pub use devices::AdminDevicesPage;
pub use layout::AdminLayout;
pub use libraries::AdminLibrariesPage;
pub use linked_accounts::AdminLinkedAccountsPage;
pub use overview::AdminOverviewPage;
pub use plugins::AdminPluginsPage;
pub use streaming::AdminStreamingPage;
pub use users::AdminUsersPage;
