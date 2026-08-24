//! Shared chrome for every `/admin/*` route: nav between the sub-areas,
//! the `is_admin` gate (bounces a non-admin caller back to `/` instead of
//! each sub-page re-checking), and the `Outlet` that renders whichever
//! admin sub-route matched.

use dioxus::prelude::*;

use crate::auth::use_auth;
use crate::route::Route;

#[component]
pub fn AdminLayout() -> Element {
    let auth = use_auth();
    let nav = use_navigator();

    // Non-admin (or logged-out) callers never see admin content — bounce
    // to home. Real auth-required-route handling (redirect-with-return-to,
    // etc.) is a later agent's concern; this is the minimal is_admin gate
    // the design doc calls for ("is_admin only").
    use_effect(move || {
        if !*auth.is_admin.read() {
            nav.push(Route::Home {});
        }
    });

    if !*auth.is_admin.read() {
        return rsx! { Fragment {} };
    }

    rsx! {
        div { class: "admin-layout",
            nav { class: "admin-nav",
                Link { to: Route::AdminOverview {}, "Overview" }
                Link { to: Route::AdminLibraries {}, "Libraries" }
                Link { to: Route::AdminStreaming {}, "Streaming" }
                // One entry, not two: the former "Providers" page and this
                // one both edited the same `provider.*` credentials, so they
                // were merged rather than left to fight over the same rows —
                // see `admin::api_management`'s doc comment.
                Link { to: Route::AdminApiManagement {}, "API Management" }
                Link { to: Route::AdminPlugins {}, "Apps & Plugins" }
                Link { to: Route::AdminDevices {}, "Devices" }
                Link { to: Route::AdminUsers {}, "Users" }
                Link { to: Route::AdminLinkedAccounts {}, "Linked Accounts" }
            }
            div { class: "admin-content",
                Outlet::<Route> {}
            }
        }
    }
}
