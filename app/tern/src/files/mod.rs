//! File contents: the buffers of the files file blocks show, where they
//! live, and how windows edit them together.
//!
//! The [`hub`] of the host that owns a file (in its daemon, or in process
//! when a window has none) holds the authoritative buffer, reads, writes
//! and watches the file, sequences every window's changes and journals
//! unsaved work for hot exit ([`journal`]). Each window keeps a replica it
//! edits at once and syncs through [`client::Files`]: typing never waits on
//! the hub, a network or a disk. They speak the [`wire`] messages inside
//! the daemon protocol. [`diff`] turns two texts into one change (a reload
//! from disk, a conflict after a hub lost a buffer). The hub's `git` side
//! reads a file's stored versions (index, `HEAD`) for the inline diff and
//! stages hunks.
//!
//! Directory listings and file-system operations belong to the file tree
//! (`crate::filetree`, `stencil_files`); this module owns file *contents*.

pub mod client;
pub mod diff;
#[cfg(native)]
pub(crate) mod disk;
pub mod format;
#[cfg(native)]
mod git;
#[cfg(native)]
pub mod hub;
#[cfg(native)]
mod journal;
#[cfg(native)]
pub(crate) mod lsp;
#[cfg(all(test, native))]
pub(crate) mod tests;
pub mod wire;

/// Whether a viewer can consume the hub's decoded rope rather than the file's
/// original bytes. Some text models, documents, archives and fact cards have
/// both representations.
pub(crate) const fn accepts_text(kind: stencil_code::Kind) -> bool {
	use stencil_code::Kind;
	kind.is_text()
		|| matches!(kind, Kind::Model | Kind::Document | Kind::Archive | Kind::Unsupported)
}

/// Binary PLY coordinates need not contain a NUL. The format declaration
/// comes before the vertex data and names its encoding explicitly.
pub(crate) fn binary_ply(head: &[u8]) -> bool {
	let Some(header) = head
		.strip_prefix(b"ply\n")
		.or_else(|| head.strip_prefix(b"ply\r\n"))
	else {
		return false;
	};
	for line in header.split(|&b| b == b'\n') {
		let mut words = line
			.split(u8::is_ascii_whitespace)
			.filter(|s| !s.is_empty());
		match words.next() {
			Some(b"format") => return words.next() != Some(b"ascii"),
			Some(b"end_header") => break,
			_ => {},
		}
	}
	// An incomplete header is not evidence that the file is text.
	true
}

/// Decide on the raw prefix, before a text decoder can change a signature or
/// corrupt a binary that contains no NUL in its first block.
pub(crate) fn requires_bytes(path: &std::path::Path, head: &[u8]) -> bool {
	let head = &head[..head.len().min(stencil_editor::SNIFF_LEN)];
	if stencil_filetype::sniff_binary(head) {
		return true;
	}
	let kind = stencil_editor::sniff(path, head);
	!accepts_text(kind) || kind == stencil_code::Kind::Model && binary_ply(head)
}
