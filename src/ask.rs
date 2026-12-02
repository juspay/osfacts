//! The ask types: what a verb was asked to report.
//!
//! These live in the library, not the binary, because the Linux reader names
//! them. The parser does not: it stays in `osfacts`'s own `cli` module, so
//! `osfacts-privileged` cannot reach a flag parser even by accident.

use crate::Facet;

/// The `socket-holders` ask: one unix socket PATH, and whether to name the
/// holders as well as count them.
///
/// The path is positional and mandatory, not a facet: the holder set IS this
/// verb's answer, so — unlike `snapshot` and `host` — there is no "at least
/// one facet required" rule to enforce. `--procs` is the one composable facet,
/// and it costs holder *identity*, never the holder set.
#[derive(Debug)]
pub struct SocketHoldersArgs {
    pub path: std::ffi::OsString,
    pub procs: bool,
    pub json: bool,
}

#[derive(Debug, Default)]
pub struct SnapshotArgs {
    pub scope: Scope,
    pub procs: bool,
    pub ports: bool,
    pub mem: bool,
    pub start_time: bool,
    pub cpu_time: bool,
    pub uid: bool,
    pub cwd: bool,
    pub status: bool,
    pub argv: bool,
    pub json: bool,
}

impl SnapshotArgs {
    /// The facets this ask names — the answer to "what does a blind source
    /// cost me".
    ///
    /// It lives beside the flags because the flag→facet relation IS the ask,
    /// and a reader that spells it out for itself is writing that relation a
    /// second time with nothing keeping the copies in step. Both platform
    /// readers had one, and they had already drifted: darwin's named four of
    /// the nine while its sole process table gates all nine, so a `--mem`-only
    /// ask that lost `kern.proc.all` reported a `proc` row the consumer
    /// filtered out before reading an empty table as truth.
    ///
    /// Never empty — the CLI refuses an ask that names no facet — so a caller
    /// needs no fallback for "the ask named nothing".
    pub fn asked_facets(&self) -> Vec<Facet> {
        [
            (self.procs, Facet::Proc),
            (self.ports, Facet::Ports),
            (self.mem, Facet::Mem),
            (self.start_time, Facet::StartTime),
            (self.cpu_time, Facet::CpuTime),
            (self.uid, Facet::Uid),
            (self.cwd, Facet::Cwd),
            (self.status, Facet::Status),
            (self.argv, Facet::Argv),
        ]
        .into_iter()
        .filter_map(|(asked, facet)| asked.then_some(facet))
        .collect()
    }
}

#[derive(Debug, Default)]
pub struct HostArgs {
    pub load: bool,
    pub mem: bool,
    pub cpu: bool,
    pub net: bool,
    pub disk: bool,
    pub json: bool,
}

#[derive(Debug, Clone, Default)]
pub enum Scope {
    /// No scope flag: the whole host. The CLI's own default, stated here so
    /// `SnapshotArgs` can start from `Default` instead of a positional tuple.
    #[default]
    Host,
    Roots(Vec<u32>),
    Pids(Vec<u32>),
}
