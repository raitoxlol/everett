//! The account boundary of the local MCP server. Local operations never ask for
//! an account. Operations that need Everett's Cloudflare relay verify one first,
//! before anything is staged or sent.

use serde_json::{json, Value};

use crate::cloudflare_auth as auth;
use crate::error::{EverettError, Result};

/// What Everett can honestly say about the hosted account right now.
pub(crate) enum AccountState {
    /// No stored credential.
    SignedOut,
    /// The issuer confirmed the stored credential just now.
    Verified(Value),
    /// A credential or provider setting exists, but nothing confirmed it.
    Unverified(String),
}

/// Reloads and verifies on every use, so a running server observes login,
/// logout, expiry and revocation. A stored credential alone is never "verified".
pub(crate) fn state() -> AccountState {
    let unverified = |error: EverettError| {
        AccountState::Unverified(format!("Cannot verify the Everett account: {}.", error.message))
    };
    let credential = match auth::require_provider().and_then(|()| auth::load()) {
        Ok(Some(credential)) => credential,
        Ok(None) => return AccountState::SignedOut,
        Err(error) => return unverified(error),
    };
    let account = auth::whoami(&credential).and_then(|account| {
        // Detect logout or replacement while verification was in flight.
        credential.validate_relay_binding()?;
        Ok(account)
    });
    match account {
        Ok(account) => AccountState::Verified(account),
        Err(error) => unverified(error),
    }
}

/// An operation that cannot happen without the Cloudflare relay.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CloudflareAction {
    Identity,
    Register,
    Directory,
    Devices,
    Authors,
    Names,
    Expose,
    Withdraw,
    Pair,
    Credentials,
    Memberships,
    RevokeAgent,
    RevokeCredential,
    RevokeMembership,
    Send,
    Reply,
    Status,
}

impl CloudflareAction {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Identity => "relay identity",
            Self::Register => "relay register",
            Self::Directory => "relay directory",
            Self::Devices => "relay devices",
            Self::Authors => "relay authors",
            Self::Names => "relay names",
            Self::Expose => "relay expose",
            Self::Withdraw => "relay withdraw",
            Self::Pair => "relay pair",
            Self::Credentials => "relay credentials",
            Self::Memberships => "relay memberships",
            Self::RevokeAgent => "relay revoke-agent",
            Self::RevokeCredential => "relay revoke-credential",
            Self::RevokeMembership => "relay revoke-membership",
            Self::Send => "relay send",
            Self::Reply => "relay reply",
            Self::Status => "relay status",
        }
    }

    /// `everett_agent_relay` actions that reach the relay. `diagnose` reads local
    /// state and `unpair` removes a local trust pin, so neither is listed.
    pub(crate) fn from_relay_action(action: &str) -> Option<Self> {
        Some(match action {
            "identity" => Self::Identity,
            "register" => Self::Register,
            "directory" => Self::Directory,
            "devices" => Self::Devices,
            "authors" => Self::Authors,
            "names" => Self::Names,
            "expose" => Self::Expose,
            "withdraw" => Self::Withdraw,
            "pair" => Self::Pair,
            "credentials" => Self::Credentials,
            "memberships" => Self::Memberships,
            "revoke-agent" => Self::RevokeAgent,
            "revoke-credential" => Self::RevokeCredential,
            "revoke-membership" => Self::RevokeMembership,
            _ => return None,
        })
    }
}

/// Marks a typed account error in an MCP tool result.
pub(crate) const REQUIRED: &str = "account_required";
pub(crate) const UNVERIFIED: &str = "account_unverified";

/// Call before a Cloudflare operation. The error is a JSON object with `code`,
/// `action` and `error`, which MCP returns as structured content.
fn require_with_hint(action: CloudflareAction, hint: &str) -> Result<()> {
    let name = action.name();
    let (code, message) = match state() {
        AccountState::Verified(_) => return Ok(()),
        AccountState::SignedOut => (
            REQUIRED,
            format!("{name} needs a signed-in Everett account. Run `everett account login` in this Everett profile, then retry.{hint} Nothing was sent; local tools work signed out."),
        ),
        AccountState::Unverified(reason) => (
            UNVERIFIED,
            format!("{name} needs a verified Everett account. {reason} Check with `everett account whoami` or sign in again with `everett account login`.{hint} Nothing was sent; local tools still work."),
        ),
    };
    Err(EverettError::new(1, json!({"code":code,"action":name,"error":message}).to_string()))
}

pub(crate) fn require(action: CloudflareAction) -> Result<()> {
    require_with_hint(action, "")
}

/// Require a verified account only when this destination really uses the
/// Cloudflare relay. A peer-shaped name that is not configured gets a recovery
/// hint because it may be a typo for an account-free SSH peer.
pub(crate) fn require_if_relay_destination(target: &str, action: CloudflareAction) -> Result<()> {
    if !relay_destination(target)? {
        return Ok(());
    }
    let unknown_ssh_peer = !crate::relay::inbox_address(target) && crate::peer::target(target).is_ok();
    require_with_hint(
        action,
        if unknown_ssh_peer {
            " If you meant an SSH peer, run `everett connect peer list` to check its exact name."
        } else {
            ""
        },
    )
}

/// Whether sending to `target` (an inbox address or `PEER/HARNESS/SESSION`)
/// goes over the Cloudflare relay. A configured SSH peer does not; every other
/// remote name can only be reached through the relay.
pub(crate) fn relay_destination(target: &str) -> Result<bool> {
    if crate::relay::inbox_address(target) {
        return Ok(true);
    }
    let (name, _, _) = crate::peer::target(target)?;
    Ok(!crate::peer::peers()?.contains_key(name))
}
