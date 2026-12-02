//! Pure + shared surface for the osfacts binaries and its test suite.
//!
//! The Linux reader lives here rather than in `main`, because two binaries —
//! `osfacts` and `osfacts-privileged` — must ask the kernel the same questions
//! and cannot each carry a copy of the reader. Darwin's reader stays in its
//! binary: one binary uses it. Alongside them live the versioned schema, the
//! pure address-slot decode, the pure `/proc` address word-swap, the pure
//! darwin `pcblist_n` decode + merge, and the pure unix-socket decoders both
//! platforms' holder readers stand on — the pieces proptest and unit tests pin
//! without touching the OS.

pub mod ask;
pub mod decode;
#[cfg(target_os = "linux")]
pub mod linux;
pub mod pcblist;
pub mod proc_addr;
pub mod schema;
pub mod unix_socket;

pub use decode::{slot_from_vflag, AddressSlot, AF_INET, AF_INET6, INI_IPV4, INI_IPV6};
pub use pcblist::{
    attribute_host_listeners, decode_host_listeners, HostListener, TCP_STATE_LISTEN,
};
pub use proc_addr::{decode_network_hex, decode_proc_hex, encode_hex, encode_proc_hex};
pub use schema::{
    blind_or_empty, encode_tsv_string, encode_tsv_strings, errno_name, hex_bytes, sanitize_name,
    source_error, Attribution, Cpu, Disk, Document, Facet, HostMemory, HostSnapshot, Load, Memory,
    Network, Port, Proc, ProcessArgv, ProcessCpuTime, ProcessCwd, ProcessStatus, ProcessUid,
    Snapshot, SocketHolders, SourceError, StartTime, Swap, Unreadable, BLIND_OR_EMPTY, END_MARKER,
    SCHEMA_VERSION,
};
pub use unix_socket::{darwin_sockaddr_un_path, unix_socket_inodes};
