//! What a transformation and a compilation leave on the heap: nothing.
//!
//! The tables of a document tree are heap memory that only the tree's destructor frees, and a
//! `bumpalo::Bump` runs no destructors, so every way a run makes a tree is here once.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::sync::Arc;

use xslt2::{
    Arena, Compiler, MemoryResolver, NameTable, QName, SchemaContext, SourceValidation,
    TransformOptions, XsltFunctions,
};

thread_local! {
    /// The bytes this thread has allocated and not freed.
    static LIVE: Cell<isize> = const { Cell::new(0) };
}

struct Counting;

fn count(bytes: isize) {
    let _ = LIVE.try_with(|live| live.set(live.get() + bytes));
}

// SAFETY: every call is passed on to `System` unchanged.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        count(layout.size() as isize);
        System.alloc(layout)
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        count(-(layout.size() as isize));
        System.dealloc(ptr, layout)
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        count(size as isize - layout.size() as isize);
        System.realloc(ptr, layout, size)
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

/// Runs `job` a few times to fill what is meant to last (the name table, lazily built statics),
/// then checks that further runs keep nothing.
fn assert_keeps_nothing(what: &str, mut job: impl FnMut()) {
    for _ in 0..3 {
        job();
    }
    let before = LIVE.get();
    for _ in 0..5 {
        job();
    }
    assert_eq!(LIVE.get() - before, 0, "bytes kept by five rounds: {what}");
}

const SOURCE: &str = r#"<in xmlns:p="urn:p">
  <item id="a" p:k="1">one</item>
  <item id="b" xml:id="x">two</item>
</in>"#;

fn sheet(declarations: &str) -> String {
    format!(
        r#"<xsl:stylesheet version="2.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform"
             xmlns:xs="http://www.w3.org/2001/XMLSchema">{declarations}</xsl:stylesheet>"#
    )
}

#[test]
fn a_transformation_keeps_nothing() {
    let cases = [
        (
            "a copy",
            r#"<xsl:template match="/"><xsl:copy-of select="."/></xsl:template>"#,
        ),
        (
            "a stripped source",
            r#"<xsl:strip-space elements="*"/>
               <xsl:template match="/"><xsl:copy-of select="."/></xsl:template>"#,
        ),
        (
            "temporary trees",
            r#"<xsl:variable name="g"><g/></xsl:variable>
               <xsl:template match="/"><xsl:for-each select="1 to 40"><xsl:variable name="v"><v a="1">t</v></xsl:variable
                 ><xsl:copy-of select="$v, $g"/><xsl:document><d/></xsl:document></xsl:for-each></xsl:template>"#,
        ),
        (
            "parentless nodes",
            r#"<xsl:template match="/"><xsl:variable name="v" as="node()*"><e/><xsl:attribute name="a" select="1"
                 /><xsl:comment>c</xsl:comment></xsl:variable><out><xsl:copy-of select="$v[2], $v[1]"/></out></xsl:template>"#,
        ),
        (
            "messages",
            r#"<xsl:template match="/"><xsl:message><m>hello</m></xsl:message><out/></xsl:template>"#,
        ),
        (
            "result documents",
            r#"<xsl:template match="/"><xsl:for-each select="1 to 20"><xsl:result-document href="r{.}.xml"><r/></xsl:result-document></xsl:for-each></xsl:template>"#,
        ),
        (
            "keys and documents",
            r#"<xsl:key name="k" match="item" use="@id"/>
               <xsl:template match="/"><out><xsl:copy-of select="key('k', 'a'), doc('urn:other'), id('x')"/></out></xsl:template>"#,
        ),
        (
            "an error in a run",
            r#"<xsl:template match="/"><out><xsl:variable name="v"><v/></xsl:variable><xsl:copy-of select="$v"/><xsl:sequence select="error()"/></out></xsl:template>"#,
        ),
    ];
    for (what, declarations) in cases {
        let names = NameTable::new();
        let functions = XsltFunctions::new();
        let compiled = Compiler::new(&names, &functions)
            .with_resolver(Arc::new(
                MemoryResolver::new().with("urn:other", "<other>o</other>"),
            ))
            .compile_str(&sheet(declarations), "urn:sheet")
            .expect(what);
        assert_keeps_nothing(what, || {
            let arena = Arena::new();
            let outcome = compiled
                .transformation(&arena, TransformOptions::default())
                .transform_source("urn:in", SOURCE);
            match outcome {
                Ok(outcome) => {
                    if outcome.primary.is_some() {
                        compiled.serialize_primary(&outcome).expect(what);
                    }
                }
                Err(e) => assert!(what == "an error in a run", "{what}: {e}"),
            }
        });
        assert_keeps_nothing("a source that is not well-formed", || {
            let arena = Arena::new();
            compiled
                .transformation(&arena, TransformOptions::default())
                .transform_source("urn:in", "<in><item></in>")
                .map(|_| ())
                .expect_err("refused");
        });
    }
}

#[test]
fn an_arena_shared_by_runs_frees_them_all() {
    let names = NameTable::new();
    let functions = XsltFunctions::new();
    let compiled = Compiler::new(&names, &functions)
        .compile_str(
            &sheet(r#"<xsl:template match="/"><xsl:copy-of select="."/></xsl:template>"#),
            "urn:sheet",
        )
        .unwrap();
    assert_keeps_nothing("thirty runs in one arena", || {
        let arena = Arena::new();
        // A result outlives the run and the outcome it came from, not the arena.
        let results: Vec<_> = (0..30)
            .map(|_| {
                compiled
                    .transformation(&arena, TransformOptions::default())
                    .transform_source("urn:in", SOURCE)
                    .unwrap()
                    .primary
                    .expect("a result")
            })
            .collect();
        for doc in results {
            assert!(doc.create_navigator().document().serial() == doc.serial());
        }
    });
}

#[test]
fn a_schema_aware_transformation_keeps_nothing() {
    let functions = XsltFunctions::new();
    let schema = r#"<xs:schema xmlns:xs="http://www.w3.org/2001/XMLSchema"><xs:element name="in"><xs:complexType><xs:sequence>
        <xs:element name="n" type="xs:int" maxOccurs="unbounded"/></xs:sequence></xs:complexType></xs:element></xs:schema>"#;
    let context = SchemaContext::builder()
        .schema_str(schema, "urn:schema")
        .build()
        .expect("a schema");
    let compiled = Compiler::schema_aware(&context, &functions)
        .compile_str(
            &sheet(
                r#"<xsl:strip-space elements="*"/>
                   <xsl:template match="/"><xsl:copy-of select="." validation="strict"/></xsl:template>"#,
            ),
            "urn:sheet",
        )
        .expect("a stylesheet");
    assert_keeps_nothing("a validated source", || {
        let arena = Arena::new();
        let options = TransformOptions {
            source_validation: SourceValidation::Strict,
            ..TransformOptions::default()
        };
        let outcome = compiled
            .transformation(&arena, options)
            .transform_source("urn:in", "<in> <n>1</n> <n>2</n> </in>")
            .expect("valid");
        compiled.serialize_primary(&outcome).unwrap();
    });
}

#[test]
fn a_compilation_keeps_nothing() {
    let names = NameTable::new();
    let functions = XsltFunctions::new();
    let text = sheet(
        r#"<xsl:include href="urn:inc"/><xsl:template name="main"><out><xsl:call-template name="t"/></out></xsl:template>"#,
    );
    let included = sheet(r#"<xsl:template name="t"><t/></xsl:template>"#);
    assert_keeps_nothing("a compilation", || {
        let compiled = Compiler::new(&names, &functions)
            .with_resolver(Arc::new(MemoryResolver::new().with("urn:inc", &included)))
            .compile_str(&text, "urn:sheet")
            .expect("a stylesheet");
        let arena = Arena::new();
        compiled
            .transformation(&arena, TransformOptions::default())
            .with_initial_template(QName::local("main"))
            .transform_without_source()
            .expect("a result");
    });
}
