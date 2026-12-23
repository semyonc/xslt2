//! Simple content (§5.7.2) and attribute value templates (§5.6): the string an `xsl:value-of`,
//! `xsl:attribute`, `xsl:comment`, `xsl:processing-instruction` or `xsl:namespace` makes from a
//! value, and the effective value of an attribute value template.
//!
//! §5.7.2 Constructing Simple Content:
//!
//! > 1. Zero-length text nodes in the sequence are discarded.
//! > 2. Adjacent text nodes in the sequence are merged into a single text node.
//! > 3. The sequence is atomized.
//! > 4. Every value in the atomized sequence is cast to a string.
//! > 5. The strings within the resulting sequence are concatenated, with a (possibly zero-length)
//! >    separator inserted between successive strings. The default separator is a single space.
//!
//! §5.6: "The value of an attribute value template … the result of evaluating each expression is
//! converted to a string … using the rules given in 5.7.2 Constructing Simple Content", with a
//! single space as the separator; in backwards compatible mode (§3.8, §5.6, §11.4.3) only the first
//! atomized item is kept.
//!
//! Each node kind, each common atomic type, the empty sequence, runs of text nodes (zero-length ones
//! among them), separators, backwards compatible mode, and — schema-aware — typed values, list
//! types and element-only content, through the public API.

mod common;

use std::sync::Arc;

use xsd_schema::namespace::NameTable;
use xslt2::{
    Arena, Compiler, MemoryResolver, Resolver, SchemaContext, SourceValidation, TransformOptions,
    XsltError, XsltFunctions,
};

const NS: &str = "http://www.w3.org/1999/XSL/Transform";

/// A source with each node kind: attributes (one zero-length), an element of mixed content, a text
/// node, a comment and a processing instruction.
const SOURCE: &str =
    r#"<doc a="x" e="" n="3"><m>mixed <b>bold</b> tail</m><t>text</t><!--c--><?p data?><z/></doc>"#;

fn sheet(top: &str) -> String {
    format!(
        "<xsl:stylesheet version=\"2.0\" xmlns:xsl=\"{NS}\" \
           xmlns:xs=\"http://www.w3.org/2001/XMLSchema\" xmlns:f=\"urn:f\" \
           exclude-result-prefixes=\"xs f\">\
           <xsl:output omit-xml-declaration=\"yes\"/>{top}</xsl:stylesheet>"
    )
}

/// Runs `top` (the declarations of a stylesheet) over `SOURCE` on a basic processor.
fn run(top: &str) -> Result<String, XsltError> {
    let names = NameTable::new();
    let functions = XsltFunctions::new();
    let compiled =
        Compiler::new(&names, &functions).compile_str(&sheet(top), "file:///simple/main.xsl")?;
    let arena = Arena::new();
    let outcome = compiled
        .transformation(&arena, TransformOptions::default())
        .transform_source("file:///simple/in.xml", SOURCE)?;
    compiled.serialize_primary(&outcome)
}

/// A template for `/` with `body` inside `<out>`.
fn root(body: &str) -> String {
    format!("<xsl:template match=\"/\"><out>{body}</out></xsl:template>")
}

fn out(result: Result<String, XsltError>) -> String {
    match result {
        Ok(text) => text,
        Err(e) => panic!("the run failed: {e}"),
    }
}

fn code(result: Result<String, XsltError>) -> String {
    match result {
        Ok(text) => panic!("expected an error, got {text}"),
        Err(e) => e.code.to_string(),
    }
}

// ── Each node kind: its string value, which is its typed value when untyped ──

/// §5.7.2 step 3 on an untyped node: its typed value is its string value as `xs:untypedAtomic`
/// (an attribute, a text node, an element, a document node), or as `xs:string` (a comment, a
/// processing instruction) — XPath 2.0 §2.5.2, §I.2.
#[test]
fn each_untyped_node_kind_contributes_its_string_value() {
    let body = r#"<v><xsl:value-of select="doc/@a"/></v><v><xsl:value-of select="doc/t/text()"/></v><v><xsl:value-of select="doc/m"/></v><v><xsl:value-of select="doc/comment()"/></v><v><xsl:value-of select="doc/processing-instruction()"/></v><v><xsl:value-of select="/"/></v><v><xsl:value-of select="doc/@e"/></v><w a="{doc/@a}" t="{doc/t/text()}" m="{doc/m}" c="{doc/comment()}" p="{doc/processing-instruction()}" d="{/}" e="{doc/@e}"/>"#;
    assert_eq!(
        out(run(&root(body))),
        "<out><v>x</v><v>text</v><v>mixed bold tail</v><v>c</v><v>data</v>\
         <v>mixed bold tailtext</v><v/>\
         <w a=\"x\" t=\"text\" m=\"mixed bold tail\" c=\"c\" p=\"data\" d=\"mixed bold tailtext\" e=\"\"/></out>"
    );
}

/// A sequence of nodes of different kinds: one string each, separated.
#[test]
fn a_sequence_of_nodes_is_one_string_per_node() {
    let body =
        r#"<v><xsl:value-of select="doc/@*, doc/m, doc/comment()"/></v><w a="{doc/@*, doc/m}"/>"#;
    assert_eq!(
        out(run(&root(body))),
        "<out><v>x  3 mixed bold tail c</v><w a=\"x  3 mixed bold tail\"/></out>"
    );
}

// ── Atomic values: cast to xs:string ──

/// §5.7.2 step 4, "Every value in the atomized sequence is cast to a string": the canonical forms
/// of XPath 2.0 §17.1.2 — an `xs:double` in [1e-6, 1e6) without an exponent, otherwise with one;
/// `xs:decimal` without trailing zeros; `xs:boolean`; `xs:date` with its timezone.
#[test]
fn atomic_values_are_cast_to_their_canonical_strings() {
    let items = "1e0, 1.5e0, 1e7, 1e-7, 0e0, -0e0, xs:double('INF'), xs:double('-INF'), \
                 xs:double('NaN'), xs:float(0.1), 1.50, 3, -0.0, true(), false(), \
                 xs:date('2026-12-21'), xs:date('2026-12-21+01:00'), 'str', xs:untypedAtomic('u'), \
                 xs:anyURI('urn:x'), xs:QName('xs:integer')";
    let expected = "1 1.5 1.0E7 1.0E-7 0 -0 INF -INF NaN 0.1 1.5 3 0 true false 2026-12-21 \
                    2026-12-21+01:00 str u urn:x xs:integer";
    let body = format!(r#"<v><xsl:value-of select="{items}"/></v><w a="{{{items}}}"/>"#);
    assert_eq!(
        out(run(&root(&body))),
        format!("<out><v>{expected}</v><w a=\"{expected}\"/></out>")
    );
    // One item alone.
    let body = r#"<v><xsl:value-of select="1e7"/></v><v><xsl:value-of select="1.50"/></v><v><xsl:value-of select="false()"/></v><w a="{1e-7}" b="{1.50}" c="{true()}" d="{xs:date('2026-12-21Z')}"/>"#;
    assert_eq!(
        out(run(&root(body))),
        "<out><v>1.0E7</v><v>1.5</v><v>false</v><w a=\"1.0E-7\" b=\"1.5\" c=\"true\" d=\"2026-12-21Z\"/></out>"
    );
}

/// §5.7.2: the empty sequence gives the zero-length string; §5.6: "If the atomized sequence is
/// empty, the result is a zero-length string."
#[test]
fn the_empty_sequence_is_the_zero_length_string() {
    let body = r#"<v><xsl:value-of select="()"/></v><v><xsl:value-of select="doc/nothing"/></v><w a="{()}" b="[{doc/nothing}]"/>"#;
    assert_eq!(
        out(run(&root(body))),
        "<out><v/><v/><w a=\"\" b=\"[]\"/></out>"
    );
}

// ── Runs of text nodes ──

/// §5.7.2 steps 1 and 2: adjacent text nodes are merged before atomization, so they are never
/// separated (a function returning the text nodes `[`, `0`, `]` makes `[0]`, not `[ 0 ]`); a text
/// node with another item between is a run of its own; zero-length text nodes are discarded, a run
/// that is zero-length as a whole too.
#[test]
fn adjacent_text_nodes_merge_and_zero_length_ones_are_discarded() {
    let functions = r#"<xsl:function name="f:t"><xsl:text>[</xsl:text><xsl:text>0</xsl:text><xsl:text>]</xsl:text></xsl:function><xsl:function name="f:z"><xsl:text>a</xsl:text><xsl:value-of select="''"/><xsl:text>b</xsl:text></xsl:function><xsl:function name="f:e"><xsl:value-of select="''"/></xsl:function>"#;
    let body = r#"<v><xsl:value-of select="f:t()"/></v><v><xsl:value-of select="f:t(), 1, f:t()"/></v><v><xsl:value-of select="f:z()"/></v><v><xsl:value-of select="1, f:e(), 2"/></v><v><xsl:value-of select="f:e(), f:e()"/></v><v><xsl:value-of select="f:e(), 1"/></v><v><xsl:value-of select="1, f:e()"/></v><v><xsl:value-of select="doc/t/text(), doc/t/text()"/></v><v><xsl:value-of select="doc/t/text(), '', doc/t/text()"/></v><v><xsl:value-of select="f:t(), doc/t/text(), f:e(), f:z()" separator="|"/></v><w a="{f:t()}" b="{f:t(), 1, f:t()}" c="{1, f:e(), 2}" d="{f:e(), f:e()}" e="{doc/t/text(), doc/t/text()}"/>"#;
    assert_eq!(
        out(run(&format!("{functions}{}", root(body)))),
        "<out><v>[0]</v><v>[0] 1 [0]</v><v>ab</v><v>1 2</v><v/><v>1</v><v>1</v><v>texttext</v>\
         <v>text  text</v><v>[0]textab</v>\
         <w a=\"[0]\" b=\"[0] 1 [0]\" c=\"1 2\" d=\"\" e=\"texttext\"/></out>"
    );
}

// ── Separators ──

/// §11.4.2: "If the separator attribute is present, then the effective value of this attribute
/// is used to separate adjacent items"; it is an attribute value template. The default is a single
/// space with `select`, the zero-length string with a sequence constructor (§11.4.2, §11.3).
#[test]
fn separators_are_the_attribute_or_the_default_of_the_instruction() {
    let body = r#"<v><xsl:value-of select="1, 2, 3" separator="-"/></v><v><xsl:value-of select="1, 2, 3" separator=""/></v><v><xsl:value-of select="1, 2, 3" separator="{concat('+', '')}"/></v><v><xsl:value-of select="doc/@a, doc/@n" separator=", "/></v><v><xsl:value-of select="'only'" separator="-"/></v><v><xsl:value-of><xsl:sequence select="1, 2"/></xsl:value-of></v><v><xsl:value-of separator="/"><xsl:sequence select="1, 2"/><xsl:text>t</xsl:text></xsl:value-of></v><w><xsl:attribute name="a" select="1, 2" separator=","/><xsl:attribute name="b" select="doc/@a, doc/@n"/><xsl:attribute name="c"><xsl:sequence select="1, 2"/></xsl:attribute></w>"#;
    assert_eq!(
        out(run(&root(body))),
        "<out><v>1-2-3</v><v>123</v><v>1+2+3</v><v>x, 3</v><v>only</v><v>12</v><v>1/2/t</v>\
         <w a=\"1,2\" b=\"x 3\" c=\"12\"/></out>"
    );
}

/// `xsl:comment`, `xsl:processing-instruction` and `xsl:namespace` build their value by the same
/// rules (§11.6, §11.7, §11.7.1).
#[test]
fn comments_instructions_and_namespaces_take_simple_content() {
    let body = r#"<xsl:comment select="1, doc/@a"/><xsl:processing-instruction name="p" select="'a', doc/t"/><e><xsl:namespace name="q" select="'urn:', 'q'" /></e><e><xsl:namespace name="r" select="concat('urn:', doc/@a)"/></e>"#;
    assert_eq!(
        out(run(&root(body))),
        "<out><!--1 x--><?p a text?><e xmlns:q=\"urn: q\"/><e xmlns:r=\"urn:x\"/></out>"
    );
}

// ── Backwards compatible mode ──

/// §11.4.2: "If no separator attribute is present, and if the select attribute is present, then
/// all items in the atomized result sequence other than the first are ignored" when backwards
/// compatible behavior is enabled (§9.10 row 5); with a separator every item is kept. §5.6 / §9.10
/// row 6: an attribute value template keeps only the first item — the string value of the first
/// node, as XSLT 1.0 took it.
#[test]
fn backwards_compatible_mode_keeps_the_first_item_only() {
    let body = r#"<v><xsl:value-of select="doc/*" version="1.0"/></v><v><xsl:value-of select="doc/@*" version="1.0" separator="-"/></v><v><xsl:value-of select="()" version="1.0"/></v><w xsl:version="1.0" a="{doc/*}" b="{doc/@*}" c="{()}"/><w a="{doc/@*}"/>"#;
    assert_eq!(
        out(run(&root(body))),
        "<out><v>mixed bold tail</v><v>x--3</v><v/><w a=\"mixed bold tail\" b=\"x\" c=\"\"/><w a=\"x  3\"/></out>"
    );
}

// ── Errors keep their codes ──

/// A dynamic error in the expression is the error of the instruction: FOAR0001 for `1 div 0`
/// (F&O §6.2.4), whatever builds the string.
#[test]
fn an_error_in_the_expression_keeps_its_code() {
    for body in [
        r#"<xsl:value-of select="1 div 0"/>"#,
        r#"<xsl:value-of select="1, 1 div 0" separator="-"/>"#,
        r#"<w a="{1 div 0}"/>"#,
        r#"<w a="x{1, 1 div 0}y"/>"#,
        r#"<w><xsl:attribute name="a" select="1 div 0"/></w>"#,
        r#"<xsl:comment select="1 div 0"/>"#,
    ] {
        assert_eq!(code(run(&root(body))), "FOAR0001", "{body}");
    }
    // In backwards compatible mode `1 div 0` is the xs:double INF (§3.8); a failed cast is FORG0001.
    for body in [
        r#"<w a="{xs:date('nope')}" xsl:version="1.0"/>"#,
        r#"<xsl:value-of select="xs:date('nope')" version="1.0"/>"#,
    ] {
        assert_eq!(code(run(&root(body))), "FORG0001", "{body}");
    }
}

// ── Schema-aware: typed values ──

const TYPED_MAIN: &str = "file:///simple/typed.xsl";
const TYPED_XSD: &str = "file:///simple/typed.xsd";

/// `r` holds `x` elements of simple content `xs:decimal`, with an `xs:integer` attribute `q`, an
/// `xs:decimal` attribute `p` and an `xs:NMTOKENS` (list) attribute `l`; `w` has element-only
/// content; `m` is mixed.
const SCHEMA: &str = r#"<xs:schema xmlns:xs="http://www.w3.org/2001/XMLSchema">
  <xs:element name="r">
    <xs:complexType><xs:sequence>
      <xs:element name="x" maxOccurs="unbounded">
        <xs:complexType><xs:simpleContent><xs:extension base="xs:decimal">
          <xs:attribute name="q" type="xs:integer"/>
          <xs:attribute name="p" type="xs:decimal"/>
          <xs:attribute name="l" type="xs:NMTOKENS"/>
        </xs:extension></xs:simpleContent></xs:complexType>
      </xs:element>
      <xs:element name="w"><xs:complexType><xs:sequence>
        <xs:element name="i" type="xs:string"/>
      </xs:sequence></xs:complexType></xs:element>
      <xs:element name="m"><xs:complexType mixed="true"><xs:sequence>
        <xs:element name="b" type="xs:string"/>
      </xs:sequence></xs:complexType></xs:element>
    </xs:sequence></xs:complexType>
  </xs:element>
</xs:schema>"#;

const TYPED_SOURCE: &str =
    r#"<r><x q="03" p="01.50" l=" a  b ">02.0</x><w><i>in</i></w><m> m <b>b</b> </m></r>"#;

/// Schema-aware: compiles `top` against a context with `SCHEMA`, runs it over `TYPED_SOURCE`
/// validated strictly.
fn run_typed(top: &str) -> Result<String, XsltError> {
    let main = sheet(top);
    let mut mem = MemoryResolver::new();
    mem.insert(TYPED_MAIN, &main);
    mem.insert(TYPED_XSD, SCHEMA);
    let resolver: Arc<dyn Resolver> = Arc::new(mem);
    let functions = XsltFunctions::new();
    let context = SchemaContext::builder()
        .with_resolver(Arc::clone(&resolver))
        .stylesheet_uri(TYPED_MAIN, &functions)?
        .schema_uri(TYPED_XSD)
        .build()?;
    let compiled = Compiler::schema_aware(&context, &functions)
        .with_resolver(Arc::clone(&resolver))
        .compile_uri(TYPED_MAIN)?;
    let arena = Arena::new();
    let outcome = compiled
        .transformation(&arena, TransformOptions::default())
        .with_resolver(resolver)
        .transform_source_with(
            "file:///simple/in.xml",
            TYPED_SOURCE,
            SourceValidation::Strict,
        )?;
    compiled.serialize_primary(&outcome)
}

/// §5.7.2 step 3 on a typed node: its typed value, cast to a string — `03` as `xs:integer` is `3`,
/// `01.50` as `xs:decimal` is `1.5` (XPath 2.0 §2.5.2: "The typed value of a node is … the value of
/// the node's type"); a node of a list type contributes one string per item, each separated.
#[test]
fn a_typed_node_contributes_its_typed_value() {
    let body = r#"<v><xsl:value-of select="r/x/@q"/></v><v><xsl:value-of select="r/x/@p"/></v><v><xsl:value-of select="r/x"/></v><v><xsl:value-of select="r/x/@l"/></v><v><xsl:value-of select="r/x/@l" separator="|"/></v><v><xsl:value-of select="r/x/@q, r/x/@l, r/x" separator="|"/></v><v><xsl:value-of select="r/m"/></v><w q="{r/x/@q}" p="{r/x/@p}" x="{r/x}" l="{r/x/@l}" m="{r/m}" all="{r/x/@*}"/><w xsl:version="1.0" l="{r/x/@l}" p="{r/x/@p}"/><xsl:comment select="r/x/@l"/>"#;
    assert_eq!(
        out(run_typed(&root(body))),
        "<out><v>3</v><v>1.5</v><v>2</v><v>a b</v><v>a|b</v><v>3|a|b|2</v><v> m b </v>\
         <w q=\"3\" p=\"1.5\" x=\"2\" l=\"a b\" m=\" m b \" all=\"3 1.5 a b\"/>\
         <w l=\"a\" p=\"1.5\"/><!--a b--></out>"
    );
}

/// XPath 2.0 §2.5.2: "If the type annotation denotes a complex type with element-only content,
/// then the typed value of the node is undefined. The fn:data function raises a type error
/// [err:FOTY0012] when applied to such a node" — so does simple content (§5.7.2 step 3).
#[test]
fn element_only_content_has_no_typed_value() {
    for body in [
        r#"<xsl:value-of select="r/w"/>"#,
        r#"<xsl:value-of select="r/x, r/w" separator="-"/>"#,
        r#"<w a="{r/w}"/>"#,
        r#"<w><xsl:attribute name="a" select="r/w"/></w>"#,
        r#"<xsl:value-of><xsl:sequence select="r/w"/></xsl:value-of>"#,
    ] {
        assert_eq!(code(run_typed(&root(body))), "FOTY0012", "{body}");
    }
    // Its string value is still there, through string().
    assert_eq!(
        out(run_typed(&root(
            r#"<v><xsl:value-of select="string(r/w)"/></v>"#
        ))),
        "<out><v>in</v></out>"
    );
}
