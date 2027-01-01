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

/// A binary point cloud need not contain a NUL. Check the declarations
/// before a text decoder can rewrite the bytes making up its coordinates.
pub(crate) fn binary_model(path: &std::path::Path, bytes: &[u8]) -> bool {
	let head = &bytes[..bytes.len().min(stencil_editor::SNIFF_LEN)];
	let ply = head.starts_with(b"ply\n") || head.starts_with(b"ply\r\n");
	let pcd = path
		.extension()
		.is_some_and(|ext| ext.as_encoded_bytes().eq_ignore_ascii_case(b"pcd"))
		|| head.starts_with(b"# .PCD")
		|| head.starts_with(b"#.PCD")
		|| head.starts_with(b"VERSION ")
		|| head.starts_with(b"FIELDS ");
	if !ply && !pcd {
		return head.starts_with(b"\x1f\x8b") || head.starts_with(b"PK\x03\x04");
	}
	for line in head.split(|&b| b == b'\n') {
		let mut words = line
			.split(u8::is_ascii_whitespace)
			.filter(|s| !s.is_empty());
		match words.next() {
			Some(b"format") if ply => return words.next() != Some(b"ascii"),
			Some(key) if pcd && key.eq_ignore_ascii_case(b"DATA") => {
				return !words
					.next()
					.is_some_and(|v| v.eq_ignore_ascii_case(b"ascii"));
			},
			_ => {},
		}
	}
	// A partial point-cloud header is not proof of ASCII data.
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
	!accepts_text(kind) || kind == stencil_code::Kind::Model && binary_model(path, head)
}
