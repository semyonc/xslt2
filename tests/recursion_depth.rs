//! How deep a recursive named template can go before the host stack runs out,
//! there being no tail-call elimination.
//!
//! The measurement, with the default 256 MiB worker stack, in a release build:
//! the template uses about 7.5 KB per level; without a guard it overflowed
//! between 35 000 and 36 000 levels, and the stack guard
//! (`TransformOptions::stack_limit`, about 224 MiB on this stack) ends it in the
//! depth error at about 31 000 — an error a caller can catch rather than a
//! process abort it cannot. `TransformOptions::max_recursion_depth` (40 000 by
//! default) is the second, count-based limit.
//!
//! The test itself runs a modest depth so that `cargo test` stays quick; set
//! `RECURSION_DEPTH` and `RECURSION_STACK` to repeat the measurement.
mod common;

use xsd_schema::namespace::NameTable;
use xslt2::Arena;
use xslt2::{Compiler, TransformOptions, XsltFunctions};

fn run(depth: u64) -> Result<String, xslt2::XsltError> {
    let s = format!(
        r#"<xsl:stylesheet version="2.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform"
             xmlns:xs="http://www.w3.org/2001/XMLSchema"
             exclude-result-prefixes="xs">
             <xsl:template match="/"><out><xsl:call-template name="down">
               <xsl:with-param name="n" select="{depth}"/></xsl:call-template></out></xsl:template>
             <xsl:template name="down"><xsl:param name="n" as="xs:integer"/>
               <xsl:choose>
                 <xsl:when test="$n > 0"><xsl:call-template name="down">
                   <xsl:with-param name="n" select="$n - 1"/></xsl:call-template></xsl:when>
                 <xsl:otherwise><bottom/></xsl:otherwise>
               </xsl:choose>
             </xsl:template>
           </xsl:stylesheet>"#
    );
    let names = NameTable::new();
    let functions = XsltFunctions::new();
    let compiled = Compiler::new(&names, &functions).compile_str(&s, "urn:recursion")?;
    let arena = Arena::new();
    let run = compiled.transformation(&arena, TransformOptions::default());
    let outcome = run.transform_source("urn:in", "<doc/>")?;
    compiled.serialize_primary(&outcome).map(common::body)
}

#[test]
fn measure() {
    let target: u64 = std::env::var("RECURSION_DEPTH")
        .ok()
        .and_then(|v| v.parse().ok())
        // A debug build's frames are several times larger, so the default
        // depth is chosen to fit both profiles; `RECURSION_DEPTH` repeats the real
        // measurement in `--release`.
        .unwrap_or(if cfg!(debug_assertions) {
            2_000
        } else {
            10_000
        });
    let stack: usize = std::env::var("RECURSION_STACK")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(xslt2::DEFAULT_STACK_SIZE);
    let out = xslt2::run_on_large_stack(stack, move || run(target));
    let serialized = out.expect("a recursion of this depth fits on the stack");
    assert_eq!(serialized, "<out><bottom/></out>");
    println!("recursion depth {target} on a {stack}-byte stack: ok");
}

/// Recursion through a template body in which instructions nest deeply: every
/// level of the nesting costs the evaluator's stack frame, so no instruction
/// may put its own values on that one.
#[test]
fn a_deeply_nested_body_recurses() {
    const NESTED: usize = 23;
    // A debug build's frames are several times larger.
    let depth = if cfg!(debug_assertions) { 100 } else { 2_000 };
    let sheet = format!(
        r#"<xsl:stylesheet version="2.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform">
             <xsl:template match="/"><out><xsl:call-template name="down">
               <xsl:with-param name="n" select="{depth}"/></xsl:call-template></out></xsl:template>
             <xsl:template name="down"><xsl:param name="n"/><xsl:if test="$n > 0">{}<xsl:call-template
               name="down"><xsl:with-param name="n" select="$n - 1"/></xsl:call-template>{}</xsl:if>
             </xsl:template>
           </xsl:stylesheet>"#,
        "<e>".repeat(NESTED),
        "</e>".repeat(NESTED),
    );
    let elements = xslt2::run_on_large_stack(xslt2::DEFAULT_STACK_SIZE, move || {
        let names = NameTable::new();
        let functions = XsltFunctions::new();
        let compiled = Compiler::new(&names, &functions)
            .compile_str(&sheet, "urn:nested")
            .expect("compile");
        let arena = Arena::new();
        let run = compiled.transformation(&arena, TransformOptions::default());
        let outcome = run
            .transform_source("urn:in", "<doc/>")
            .expect("a recursion of this depth fits on the stack");
        let text = compiled.serialize_primary(&outcome).expect("serialize");
        text.matches("<e>").count() + text.matches("<e/>").count()
    });
    assert_eq!(elements, depth * NESTED);
}
