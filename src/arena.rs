//! The memory of one transformation: [`Arena`].

use std::cell::{Cell, OnceCell};

use bumpalo::Bump;
use xsd_schema::document::BufferDocument;

/// How many trees the first chunk of an [`Arena`] holds; each later chunk holds twice as many as
/// the one before it.
const FIRST_CHUNK: usize = 8;

/// Enough chunks for more trees than an address space can hold.
const CHUNKS: usize = usize::BITS as usize - FIRST_CHUNK.trailing_zeros() as usize;

/// A list of trees that never moves one: each is in a box of its own.
type Chunk<'t> = Box<[OnceCell<Box<BufferDocument<'t>>>]>;

/// The memory a transformation builds its documents in, and their owner: the sources it loads, its
/// temporary trees and its result trees live until the arena is dropped, which frees all of them.
///
/// A host makes one for each run and passes it to
/// [`CompiledStylesheet::transformation`](crate::CompiledStylesheet::transformation). Several runs
/// may share one, and then nothing any of them built is freed before the arena is.
///
/// A run borrows its arena for as long as the arena lives, so after a run it can no longer be
/// moved or passed to `drop`: to free it early, end the block it is declared in, as the loop below
/// does. Stylesheets whose runs share an arena must live as long as the arena.
///
/// The [`NameTable`](crate::NameTable) is not part of the arena and keeps every name it has seen:
/// see [LIMITS.md](https://github.com/semyonc/xslt2/blob/main/doc/LIMITS.md#memory-of-a-long-running-process).
///
/// The nodes and the text of a tree are in a [`Bump`], which frees its memory without running
/// destructors. A tree also has tables on the heap, so a tree placed in a `Bump` would leave those
/// behind; the arena therefore keeps the trees themselves beside the `Bump` and drops them.
///
/// ```
/// use xslt2::{Arena, Compiler, NameTable, TransformOptions, XsltFunctions};
///
/// let names = NameTable::new();
/// let functions = XsltFunctions::new();
/// let sheet = Compiler::new(&names, &functions).compile_str(
///     r#"<out xsl:version="2.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform"
///          ><xsl:value-of select="/in"/></out>"#,
///     "urn:example:sheet",
/// )?;
/// for text in ["one", "two"] {
///     let arena = Arena::new(); // dropped, with every tree of the run, at the end of the round
///     let outcome = sheet
///         .transformation(&arena, TransformOptions::default())
///         .transform_source("urn:example:in", &format!("<in>{text}</in>"))?;
///     assert!(sheet.serialize_primary(&outcome)?.ends_with(&format!("<out>{text}</out>")));
/// }
/// # Ok::<(), xslt2::XsltError>(())
/// ```
pub struct Arena<'t> {
    bump: Bump,
    /// The trees, in the order they were kept. Chunk `n` has `FIRST_CHUNK << n` places and is
    /// allocated when the one before it is full, so no place moves and a shared reference to the
    /// arena is enough to fill one.
    chunks: [OnceCell<Chunk<'t>>; CHUNKS],
    /// How many trees `chunks` holds.
    len: Cell<usize>,
}

impl<'t> Arena<'t> {
    /// An empty arena.
    pub fn new() -> Self {
        Self {
            bump: Bump::new(),
            chunks: [const { OnceCell::new() }; CHUNKS],
            len: Cell::new(0),
        }
    }

    /// The `Bump` that holds the nodes and the text of the trees, for a host that builds a tree of
    /// its own with `xsd-schema`'s builders (see [`DocumentStore`](crate::DocumentStore)).
    ///
    /// Give the finished tree to [`DocumentStore::insert`](crate::DocumentStore::insert), not to
    /// [`Bump::alloc`]: the `Bump` would not free its tables.
    pub fn bump(&self) -> &Bump {
        &self.bump
    }

    /// Takes ownership of `doc`, which keeps its address until the arena is dropped.
    pub(crate) fn keep(&'t self, doc: BufferDocument<'t>) -> &'t BufferDocument<'t> {
        let index = self.len.get();
        self.len.set(index + 1);
        let (chunk, place) = position(index);
        let places = self.chunks[chunk]
            .get_or_init(|| (0..FIRST_CHUNK << chunk).map(|_| OnceCell::new()).collect());
        // Each index is handed out once, so the place is empty.
        places[place].get_or_init(|| Box::new(doc))
    }
}

/// The chunk and the place in it of the tree number `index`.
fn position(index: usize) -> (usize, usize) {
    // Chunks 0..n hold FIRST_CHUNK * (2^n - 1) trees together.
    let chunk = (index / FIRST_CHUNK + 1).ilog2() as usize;
    (chunk, index - FIRST_CHUNK * ((1 << chunk) - 1))
}

impl Default for Arena<'_> {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Debug for Arena<'_> {
    /// How many trees the arena holds and the bytes its `Bump` has reserved; never a tree.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Arena")
            .field("documents", &self.len.get())
            .field("bump_bytes", &self.bump.allocated_bytes())
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use xsd_schema::namespace::NameTable;

    #[test]
    fn positions_fill_the_chunks_in_order() {
        let mut expected = (0, 0);
        for index in 0..10_000 {
            assert_eq!(position(index), expected, "tree {index}");
            expected.1 += 1;
            if expected.1 == FIRST_CHUNK << expected.0 {
                expected = (expected.0 + 1, 0);
            }
        }
        assert!(position(usize::MAX - FIRST_CHUNK).0 < CHUNKS);
    }

    #[test]
    fn a_kept_tree_stays_where_it_is() {
        let names = NameTable::new();
        let arena = Arena::new();
        let kept: Vec<_> = (0..100)
            .map(|n| {
                let xml = format!("<d{n}/>");
                let doc = BufferDocument::from_reader_default(xml.as_bytes(), arena.bump(), &names)
                    .expect("a document");
                let serial = doc.serial();
                (serial, arena.keep(doc))
            })
            .collect();
        for (serial, doc) in kept {
            assert_eq!(doc.serial(), serial);
        }
    }
}
