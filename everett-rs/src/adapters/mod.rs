pub mod claude;
pub mod codex;
pub mod devin;
pub mod external;
pub mod grok;
pub mod hermes;
pub mod muse;
pub mod omp;
pub mod pi;
pub(crate) mod t3_cli;
pub mod t3code;
pub(crate) mod transcript;

pub(crate) fn scan(name: &str, since_hours: f64) -> Vec<crate::session::Session> {
    use crate::harness::Native;
    match Native::parse(name) {
        Some(Native::Claude) => claude::scan(since_hours),
        Some(Native::Codex) => codex::scan(since_hours),
        Some(Native::Omp) => omp::scan(since_hours),
        Some(Native::Pi) => pi::scan(since_hours),
        Some(Native::Hermes) => hermes::scan(since_hours),
        Some(Native::Muse) => muse::scan(since_hours),
        Some(Native::Grok) => grok::scan(since_hours),
        Some(Native::Devin) => devin::scan(since_hours),
        None => Vec::new(),
    }
}

pub(crate) fn inbox_owner_count(name: &str, id: &str) -> crate::error::Result<usize> {
    use crate::harness::Native;
    Ok(match Native::parse(name) {
        Some(Native::Claude) => claude::inbox_owner_count(id),
        Some(Native::Hermes) => usize::from(hermes::inbox_profile(id)?.is_some()),
        Some(Native::Devin) => devin::inbox_owner_count(id),
        Some(Native::Muse) => muse::inbox_owner_count(id),
        Some(Native::Codex) => codex::inbox_owner_count(id),
        _ => crate::inbox::owner_count(id, scan(name, f64::INFINITY).into_iter().map(|session| session.id)),
    })
}
