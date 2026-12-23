//! Gives up rights that a website server never needs once it is listening.

use seccompiler::{BpfProgram, Error, SeccompAction, SeccompFilter};

/// What the kernel refuses from then on.
const REFUSED: [libc::c_long; 6] = [
    // No new connection of any kind, including messages that need no connection.
    libc::SYS_socket,
    libc::SYS_connect,
    // Another way to ask for the same things, which the lines above don't cover.
    libc::SYS_io_uring_setup,
    // No other programs.
    libc::SYS_execve,
    libc::SYS_execveat,
    // No reaching into other programs of the same user.
    libc::SYS_ptrace,
];

/// Stops this program from ever again opening a network connection, sending to a
/// new address or running another program. It can still answer visitors.
///
/// # Errors
///
/// Returns an error if the kernel can't enforce this.
pub fn give_up_rights() -> Result<(), Error> {
    let not_permitted = SeccompAction::Errno(libc::EPERM.unsigned_abs());
    let filter = SeccompFilter::new(
        REFUSED.into_iter().map(|call| (call, Vec::new())).collect(),
        SeccompAction::Allow,
        not_permitted,
        std::env::consts::ARCH.try_into()?,
    )?;
    let program: BpfProgram = filter.try_into()?;
    seccompiler::apply_filter_all_threads(&program)
}
