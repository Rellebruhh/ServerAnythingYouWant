//! Gives up rights that a program doesn't need once it has started. If someone breaks
//! into it, they can't use these rights either.

use std::{error, ops::Range, path::Path};

use landlock::{
    ABI, Access, AccessFs, AccessNet, BitFlags, NetPort, PathBeneath, PathFd, Ruleset, RulesetAttr,
    RulesetCreatedAttr, RulesetStatus, Scope,
};
use libc::{c_int, c_long};
use seccompiler::{
    BpfProgram, Error, SeccompAction, SeccompCmpArgLen, SeccompCmpOp, SeccompCondition,
    SeccompFilter, SeccompRule,
};

/// Ways around the other limits, or into other programs of the same user.
const NEVER_NEEDED: [c_long; 7] = [
    // Another way to ask for the same things as below, which wouldn't be noticed.
    libc::SYS_io_uring_setup,
    // No other programs.
    libc::SYS_execve,
    libc::SYS_execveat,
    // Nothing of what others have in RAM, or have opened.
    libc::SYS_ptrace,
    libc::SYS_process_vm_readv,
    libc::SYS_process_vm_writev,
    libc::SYS_pidfd_getfd,
];

/// Everything that changes files and folders, except opening them.
const CHANGING_FILES: &[c_long] = &[
    libc::SYS_truncate,
    libc::SYS_mkdirat,
    libc::SYS_mknodat,
    libc::SYS_linkat,
    libc::SYS_symlinkat,
    libc::SYS_unlinkat,
    libc::SYS_renameat,
    libc::SYS_renameat2,
    libc::SYS_fchmod,
    libc::SYS_fchmodat,
    libc::SYS_fchown,
    libc::SYS_fchownat,
    libc::SYS_utimensat,
    libc::SYS_setxattr,
    libc::SYS_lsetxattr,
    libc::SYS_fsetxattr,
    libc::SYS_removexattr,
    libc::SYS_lremovexattr,
    libc::SYS_fremovexattr,
];

/// The older forms of these calls, which newer kinds of processors don't have.
#[cfg(target_arch = "x86_64")]
const CHANGING_FILES_BEFORE: &[c_long] = &[
    libc::SYS_creat,
    libc::SYS_mkdir,
    libc::SYS_mknod,
    libc::SYS_link,
    libc::SYS_symlink,
    libc::SYS_unlink,
    libc::SYS_rmdir,
    libc::SYS_rename,
    libc::SYS_chmod,
    libc::SYS_chown,
    libc::SYS_lchown,
    libc::SYS_utime,
    libc::SYS_utimes,
    libc::SYS_futimesat,
];

/// Stops this program from ever again opening a network connection, sending to a
/// new address or running another program. It can still answer visitors.
///
/// # Errors
///
/// Returns an error if the kernel can't enforce this.
pub fn give_up_rights() -> Result<(), Error> {
    // No new connection of any kind, including messages that need no connection.
    let connections = [libc::SYS_socket, libc::SYS_connect];
    refuse(connections.map(|call| (call, Vec::new())))
}

/// Stops this program from ever again changing a file or a folder. It can still read them, and
/// write to what it has opened before. That is for phones, where all programs of the app could
/// otherwise change what the others have saved, and nothing else can keep them apart.
///
/// Elsewhere, there would be a way around it: the kernel doesn't show a filter like this one
/// what `openat2` opens a file for. Android ends every program that uses it.
///
/// # Errors
///
/// Returns an error if the kernel can't enforce this.
pub fn change_no_files() -> Result<(), Error> {
    let mut calls: Vec<_> = CHANGING_FILES
        .iter()
        .map(|call| (*call, Vec::new()))
        .collect();
    calls.push((libc::SYS_openat, opening_to_change(2)?));
    #[cfg(target_arch = "x86_64")]
    {
        calls.extend(CHANGING_FILES_BEFORE.iter().map(|call| (*call, Vec::new())));
        calls.push((libc::SYS_open, opening_to_change(1)?));
    }
    refuse(calls)
}

/// Matches calls that open a file for more than reading it. `position` is where they say that.
fn opening_to_change(position: u8) -> Result<Vec<SeccompRule>, Error> {
    let has = |all: c_int, value: c_int| {
        let operator = SeccompCmpOp::MaskedEq(all.unsigned_abs().into());
        let condition = argument(position, operator, value)?;
        Ok(SeccompRule::new(vec![condition])?)
    };
    [
        has(libc::O_ACCMODE, libc::O_WRONLY),
        has(libc::O_ACCMODE, libc::O_RDWR),
        // An unusual way that also needs the right to write.
        has(libc::O_ACCMODE, libc::O_ACCMODE),
        has(libc::O_CREAT, libc::O_CREAT),
        // This empties the file, even if it is only opened to read it.
        has(libc::O_TRUNC, libc::O_TRUNC),
    ]
    .into_iter()
    .collect()
}

/// What a program may still do with files and TCP connections after [`keep_only`].
#[derive(Debug)]
pub struct Rights<'a> {
    /// It may read these folders and everything in them. Missing ones are skipped.
    pub read: &'a [&'a Path],
    /// It may also change files in this folder.
    pub write: &'a Path,
    /// The ports that it may connect to.
    pub connect_to: Range<u16>,
    /// The ports that it may listen on.
    pub listen_on: Range<u16>,
}

/// Gives up all other rights to files and TCP connections. This program can also no
/// longer run other programs or talk to the services of this device, which could do such
/// things for it. It keeps what it has already opened.
///
/// It must have no other threads yet, because older kernels wouldn't limit those.
///
/// Returns whether the limits on files are in force. Kernels before 5.13 have none, and
/// kernels before 6.7 have no limits on TCP ports.
///
/// # Errors
///
/// Returns an error if something that the kernel supports can't be enforced.
pub fn keep_only(rights: &Rights<'_>) -> Result<bool, Box<dyn error::Error + Send + Sync>> {
    let read = AccessFs::ReadFile | AccessFs::ReadDir;
    let change: BitFlags<AccessFs> =
        read | AccessFs::WriteFile | AccessFs::Truncate | AccessFs::MakeReg | AccessFs::RemoveFile;
    // Kernels ignore the kinds of access that they don't know yet.
    let mut rules = Ruleset::default()
        .handle_access(AccessFs::from_all(ABI::V9))?
        .handle_access(AccessNet::ConnectTcp | AccessNet::BindTcp)?
        .scope(Scope::from_all(ABI::V6))?
        .create()?
        .add_rule(PathBeneath::new(PathFd::new(rights.write)?, change))?;
    for folder in rights.read.iter().filter_map(|path| PathFd::new(path).ok()) {
        rules = rules.add_rule(PathBeneath::new(folder, read))?;
    }
    for port in rights.connect_to.clone() {
        rules = rules.add_rule(NetPort::new(port, AccessNet::ConnectTcp))?;
    }
    for port in rights.listen_on.clone() {
        rules = rules.add_rule(NetPort::new(port, AccessNet::BindTcp))?;
    }
    let result = rules.restrict_self()?;

    // Only newer kernels let the rules above cover the sockets of system services, such
    // as the one that starts programs.
    let talking_to_services = [
        (libc::SYS_socket, vec![argument_is(0, libc::AF_UNIX)?]),
        (
            libc::SYS_socketpair,
            // A stream can't be pointed at anything else later.
            vec![
                argument_is(1, libc::SOCK_DGRAM)?,
                argument_is(1, libc::SOCK_SEQPACKET)?,
            ],
        ),
    ];
    refuse(talking_to_services)?;
    Ok(result.ruleset != RulesetStatus::NotEnforced)
}

/// Gives up everything on a phone that keeping in touch with paired devices doesn't need:
/// running other programs, and all network connections except UDP. Files are for Android to
/// protect, which ends programs that ask for [`keep_only`].
///
/// # Errors
///
/// Returns an error if the kernel can't enforce this.
pub fn keep_to_udp() -> Result<(), Error> {
    // The last one is how the kernel tells which networks there are.
    let known = [
        libc::AF_UNIX,
        libc::AF_INET,
        libc::AF_INET6,
        libc::AF_NETLINK,
    ];
    let is_other = |family| argument(0, SeccompCmpOp::Ne, family);
    let others = known.into_iter().map(is_other).collect::<Result<_, _>>()?;
    let mut sockets = vec![SeccompRule::new(others)?];
    for family in [libc::AF_INET, libc::AF_INET6] {
        for connected in [libc::SOCK_STREAM, libc::SOCK_SEQPACKET, libc::SOCK_DCCP] {
            sockets.push(SeccompRule::new(vec![
                argument(0, SeccompCmpOp::Eq, family)?,
                argument(1, WITHOUT_FLAGS, connected)?,
            ])?);
        }
    }
    refuse([(libc::SYS_socket, sockets)])
}

/// Matches an argument whatever flags are added to it.
const WITHOUT_FLAGS: SeccompCmpOp = SeccompCmpOp::MaskedEq(0xF);

fn argument(position: u8, operator: SeccompCmpOp, value: c_int) -> Result<SeccompCondition, Error> {
    let value = value.unsigned_abs().into();
    let condition = SeccompCondition::new(position, SeccompCmpArgLen::Dword, operator, value);
    Ok(condition?)
}

/// Matches calls that have this argument, whatever flags are added to it.
fn argument_is(position: u8, value: c_int) -> Result<SeccompRule, Error> {
    let condition = argument(position, WITHOUT_FLAGS, value)?;
    Ok(SeccompRule::new(vec![condition])?)
}

/// Makes the kernel refuse these calls, and the ones that are never needed.
fn refuse(calls: impl IntoIterator<Item = (c_long, Vec<SeccompRule>)>) -> Result<(), Error> {
    let never_needed = NEVER_NEEDED.map(|call| (call, Vec::new()));
    let not_permitted = SeccompAction::Errno(libc::EPERM.unsigned_abs());
    let filter = SeccompFilter::new(
        calls.into_iter().chain(never_needed).collect(),
        SeccompAction::Allow,
        not_permitted,
        std::env::consts::ARCH.try_into()?,
    )?;
    let program: BpfProgram = filter.try_into()?;
    seccompiler::apply_filter_all_threads(&program)
}
