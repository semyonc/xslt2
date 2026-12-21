//! How each construct of XSLT 2.0 changes the dynamic context (§5.4), one test per
//! construct.
//!
//! Each test says which parts of the dynamic context a construct **preserves**,
//! **replaces** or **clears**. A stylesheet is the cheapest way to observe
//! them: the focus is `.`, `position()` and `last()`; `current()` is the item
//! of the innermost instruction, not of the expression being evaluated; the
//! current template rule is what `xsl:next-match` continues from; the variable
//! frame is what a local `xsl:variable` lands in; tunnel parameters are what an
//! `xsl:param tunnel="yes"` sees; and the output state is which destination the
//! events reach.

mod common;

use xsd_schema::namespace::NameTable;
use xslt2::Arena;
use xslt2::{Compiler, MemoryResolver, TransformOptions, XsltError, XsltFunctions};

fn sheet(body: &str) -> String {
    format!(
        r#"<xsl:stylesheet version="2.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform">{body}</xsl:stylesheet>"#
    )
}

fn transform(sheet: &str, source: &str) -> Result<String, XsltError> {
    let names = NameTable::new();
    let functions = XsltFunctions::new();
    let compiled = Compiler::new(&names, &functions)
        .with_resolver(std::sync::Arc::new(MemoryResolver::new()))
        .compile_str(sheet, "urn:test:sheet.xsl")?;
    let arena = Arena::new();
    let run = compiled.transformation(&arena, TransformOptions::default());
    let outcome = run.transform_source("urn:test:in.xml", source)?;
    compiled.serialize_primary(&outcome).map(common::body)
}

fn messages(sheet: &str, source: &str) -> Vec<String> {
    let names = NameTable::new();
    let functions = XsltFunctions::new();
    let compiled = Compiler::new(&names, &functions)
        .compile_str(sheet, "urn:test:sheet.xsl")
        .expect("compile");
    let arena = Arena::new();
    let run = compiled.transformation(&arena, TransformOptions::default());
    let outcome = run
        .transform_source("urn:test:in.xml", source)
        .expect("run");
    outcome.messages.into_iter().map(|m| m.content).collect()
}

const THREE: &str = "<doc><i>a</i><i>b</i><i>c</i></doc>";

/// Row 1 — `xsl:apply-templates` → matched rule: the focus is **replaced**
/// with the selected item, its position in the selection and the size of the
/// selection; `current()` becomes the focus item; the frame is new; tunnel
/// parameters are inherited.
#[test]
fn apply_templates_replaces_the_focus_and_current() {
    let s = sheet(
        r#"<xsl:template match="/"><out><xsl:apply-templates select="doc/i"/></out></xsl:template>
           <xsl:template match="i">
             <at p="{position()}" l="{last()}" v="{.}" c="{current()}"/>
           </xsl:template>"#,
    );
    assert_eq!(
        transform(&s, THREE).unwrap(),
        r#"<out><at p="1" l="3" v="a" c="a"/><at p="2" l="3" v="b" c="b"/>"#.to_owned()
            + r#"<at p="3" l="3" v="c" c="c"/></out>"#
    );
}

/// Row 1, second half — a new frame: a local variable of the calling template
/// is not visible in the matched one, and the matched template's own locals do
/// not leak back.
#[test]
fn apply_templates_opens_a_new_frame() {
    let s = sheet(
        r#"<xsl:template match="/">
             <xsl:variable name="caller" select="'outer'"/>
             <out c="{$caller}"><xsl:apply-templates select="doc/i[1]"/></out>
           </xsl:template>
           <xsl:template match="i">
             <xsl:variable name="callee" select="'inner'"/>
             <at v="{$callee}"/>
           </xsl:template>"#,
    );
    assert_eq!(
        transform(&s, THREE).unwrap(),
        r#"<out c="outer"><at v="inner"/></out>"#
    );
}

/// Row 2 — the built-in rule (§6.6): the focus is replaced as for any matched
/// rule, the **mode is unchanged**, and the parameters are passed through.
#[test]
fn a_built_in_rule_keeps_the_mode_and_passes_parameters_through() {
    let s = sheet(
        r#"<xsl:template match="/">
             <out><xsl:apply-templates select="doc" mode="m">
               <xsl:with-param name="t" select="'kept'" tunnel="yes"/>
             </xsl:apply-templates></out>
           </xsl:template>
           <xsl:template match="i" mode="m">
             <xsl:param name="t" tunnel="yes"/>
             <in mode-still="m" t="{$t}" p="{position()}" l="{last()}"/>
           </xsl:template>"#,
    );
    // `doc` has no rule in mode `m`, so the built-in rule applies templates to
    // its children in the same mode, and the tunnel parameter survives.
    assert_eq!(
        transform(&s, THREE).unwrap(),
        r#"<out><in mode-still="m" t="kept" p="1" l="3"/>"#.to_owned()
            + r#"<in mode-still="m" t="kept" p="2" l="3"/>"#
            + r#"<in mode-still="m" t="kept" p="3" l="3"/></out>"#
    );
}

/// Row 3 — `xsl:call-template`: the focus is **preserved**, `current()` is
/// preserved, and only the frame is new.
#[test]
fn call_template_preserves_the_focus_and_opens_a_new_frame() {
    let s = sheet(
        r#"<xsl:template match="/"><out><xsl:apply-templates select="doc/i"/></out></xsl:template>
           <xsl:template match="i">
             <xsl:if test="position() = 2">
               <xsl:call-template name="report"/>
             </xsl:if>
           </xsl:template>
           <xsl:template name="report">
             <at p="{position()}" l="{last()}" v="{.}" c="{current()}"/>
           </xsl:template>"#,
    );
    assert_eq!(
        transform(&s, THREE).unwrap(),
        r#"<out><at p="2" l="3" v="b" c="b"/></out>"#
    );
}

/// Row 3, second half — the current template rule is **preserved** across
/// `xsl:call-template`, so an `xsl:next-match` inside a named template
/// continues from the caller's rule.
#[test]
fn call_template_preserves_the_current_template_rule() {
    let s = sheet(
        r#"<xsl:template match="/"><out><xsl:apply-templates select="doc/i[1]"/></out></xsl:template>
           <xsl:template match="i" priority="2">
             <high/><xsl:call-template name="go"/>
           </xsl:template>
           <xsl:template match="i" priority="1"><low/></xsl:template>
           <xsl:template name="go"><xsl:next-match/></xsl:template>"#,
    );
    assert_eq!(transform(&s, THREE).unwrap(), "<out><high/><low/></out>");
}

/// Row 4 — `xsl:next-match`: the focus is preserved and the current rule is
/// **replaced** by the newly selected one, so a chain of `next-match` walks
/// down the candidate list exactly once each.
#[test]
fn next_match_replaces_the_current_rule_and_preserves_the_focus() {
    let s = sheet(
        r#"<xsl:template match="/"><out><xsl:apply-templates select="doc/i[2]"/></out></xsl:template>
           <xsl:template match="i" priority="3">(3 p={position()})<xsl:next-match/></xsl:template>
           <xsl:template match="i" priority="2">(2 p={position()})<xsl:next-match/></xsl:template>
           <xsl:template match="i" priority="1">(1 v=<xsl:value-of select="."/>)</xsl:template>"#,
    );
    // The AVT braces are literal text here, so only the last row's value-of
    // interpolates; what matters is that each rule runs once, in order.
    assert_eq!(
        transform(&s, THREE).unwrap(),
        "<out>(3 p={position()})(2 p={position()})(1 v=b)</out>"
    );
}

/// Row 5 — `xsl:for-each`: the focus is replaced, `current()` follows it, and
/// the frame is the **same** one (its slots are re-assigned per iteration).
#[test]
fn for_each_replaces_the_focus_and_reuses_the_frame() {
    let s = sheet(
        r#"<xsl:template match="/">
             <xsl:variable name="outer" select="'o'"/>
             <out><xsl:for-each select="doc/i">
               <xsl:variable name="inner" select="concat($outer, position())"/>
               <at p="{position()}" l="{last()}" v="{.}" c="{current()}" x="{$inner}"/>
             </xsl:for-each></out>
           </xsl:template>"#,
    );
    assert_eq!(
        transform(&s, THREE).unwrap(),
        r#"<out><at p="1" l="3" v="a" c="a" x="o1"/><at p="2" l="3" v="b" c="b" x="o2"/>"#
            .to_owned()
            + r#"<at p="3" l="3" v="c" c="c" x="o3"/></out>"#
    );
}

/// Row 5, correction — `xsl:for-each` **clears** the current template rule.
///
/// §5.4: "When an `xsl:for-each`, `xsl:for-each-group`, or
/// `xsl:analyze-string` instruction is evaluated … the current template rule
/// becomes null for the evaluation of that instruction", so an
/// `xsl:next-match` inside one is XTDE0560.
#[test]
fn for_each_clears_the_current_template_rule() {
    let s = sheet(
        r#"<xsl:template match="/"><out><xsl:apply-templates select="doc/i[1]"/></out></xsl:template>
           <xsl:template match="i" priority="2">
             <xsl:for-each select="."><xsl:next-match/></xsl:for-each>
           </xsl:template>
           <xsl:template match="i" priority="1"><low/></xsl:template>"#,
    );
    let e = transform(&s, THREE).expect_err("next-match inside for-each has no current rule");
    assert_eq!(e.code, "XTDE0560");
}

/// Row 9 — a pattern predicate: the candidate node is the focus, its position
/// is its position **among the siblings the step selects**, and `current()` is
/// the candidate, not the node `xsl:apply-templates` was looking at.
#[test]
fn a_pattern_predicate_sees_the_candidate_as_its_focus_and_current() {
    let s = sheet(
        r#"<xsl:template match="/"><out><xsl:apply-templates select="doc/i"/></out></xsl:template>
           <xsl:template match="i[current() = 'b']"><chosen/></xsl:template>
           <xsl:template match="i"/>"#,
    );
    assert_eq!(transform(&s, THREE).unwrap(), "<out><chosen/></out>");
}

/// Row 12 — a global variable: the focus is a singleton on the **root of the
/// tree containing the initial context node**, whatever the focus was where it
/// is first referenced.
#[test]
fn a_global_variable_is_evaluated_with_the_root_as_its_focus() {
    let s = sheet(
        r#"<xsl:variable name="where" select="name(.)"/>
           <xsl:variable name="size" select="last()"/>
           <xsl:template match="/"><out><xsl:for-each select="doc/i">
             <xsl:if test="position() = 2">
               <at here="{name(.)}" global="{$where}" gsize="{$size}"/>
             </xsl:if>
           </xsl:for-each></out></xsl:template>"#,
    );
    // `name()` of a document node is the empty string, and its singleton focus
    // has size 1 — neither is the `i` the reference was made from.
    assert_eq!(
        transform(&s, THREE).unwrap(),
        r#"<out><at here="i" global="" gsize="1"/></out>"#
    );
}

/// Row 13 — `xsl:variable` with content: everything is preserved except the
/// **output state**, which becomes a temporary tree, so the content does not
/// reach the result.
#[test]
fn a_variable_with_content_diverts_the_output_but_nothing_else() {
    let s = sheet(
        r#"<xsl:template match="/"><out><xsl:for-each select="doc/i">
             <xsl:variable name="t"><kept p="{position()}" v="{.}"/></xsl:variable>
             <xsl:if test="position() = 1">
               <xsl:copy-of select="$t"/><after p="{position()}" v="{.}"/>
             </xsl:if>
           </xsl:for-each></out></xsl:template>"#,
    );
    // The `kept` element appears once, because it was built into `$t` and only
    // the first iteration copies it out — not three times, which is what would
    // happen if the variable's content had gone straight to the result.
    assert_eq!(
        transform(&s, THREE).unwrap(),
        r#"<out><kept p="1" v="a"/><after p="1" v="a"/></out>"#
    );
}

/// Row 15 — `xsl:message`: the focus, the frame and the tunnel parameters are
/// all preserved, and the output state is a temporary tree of its own, so the
/// message content does not reach the result.
#[test]
fn a_message_preserves_the_context_and_writes_elsewhere() {
    let s = sheet(
        r#"<xsl:template match="/"><out><xsl:for-each select="doc/i">
             <xsl:message><m p="{position()}" v="{.}"/></xsl:message>
           </xsl:for-each></out></xsl:template>"#,
    );
    assert_eq!(transform(&s, THREE).unwrap(), "<out/>");
    assert_eq!(
        messages(&s, THREE),
        vec![
            r#"<m p="1" v="a"/>"#.to_string(),
            r#"<m p="2" v="b"/>"#.to_string(),
            r#"<m p="3" v="c"/>"#.to_string(),
        ]
    );
}

/// Tunnel parameters travel through constructs that do not mention them, and
/// an ordinary parameter does not (§10.1.2).
#[test]
fn tunnel_parameters_travel_and_ordinary_ones_do_not() {
    let s = sheet(
        r#"<xsl:template match="/">
             <out><xsl:apply-templates select="doc">
               <xsl:with-param name="t" select="'tunnel'" tunnel="yes"/>
               <xsl:with-param name="p" select="'plain'"/>
             </xsl:apply-templates></out>
           </xsl:template>
           <xsl:template match="doc">
             <xsl:param name="p" select="'default-at-doc'"/>
             <doc p="{$p}"><xsl:apply-templates select="i[1]"/></doc>
           </xsl:template>
           <xsl:template match="i">
             <xsl:param name="t" tunnel="yes"/>
             <xsl:param name="p" select="'default-at-i'"/>
             <i t="{$t}" p="{$p}"/>
           </xsl:template>"#,
    );
    assert_eq!(
        transform(&s, THREE).unwrap(),
        r#"<out><doc p="plain"><i t="tunnel" p="default-at-i"/></doc></out>"#
    );
}

/// Compiles `main` with `files` available to `xsl:import` and runs it on
/// `source`.
fn transform_with(files: &[(&str, &str)], main: &str, source: &str) -> Result<String, XsltError> {
    let names = NameTable::new();
    let functions = XsltFunctions::new();
    let mut resolver = MemoryResolver::new();
    for &(uri, text) in files {
        resolver.insert(uri, text);
    }
    let compiled = Compiler::new(&names, &functions)
        .with_resolver(std::sync::Arc::new(resolver))
        .compile_str(main, "file:///dc/sheet.xsl")?;
    let arena = Arena::new();
    let run = compiled.transformation(&arena, TransformOptions::default());
    let outcome = run.transform_source("urn:test:in.xml", source)?;
    compiled.serialize_primary(&outcome).map(common::body)
}

/// §10.1.2: "On any template call using an xsl:apply-templates,
/// xsl:call-template, xsl:apply-imports or xsl:next-match instruction, a set of
/// tunnel parameters is passed from the calling template to the called
/// template. This set consists of any parameters explicitly created using
/// <xsl:with-param tunnel="yes">, overlaid on a base set of tunnel
/// parameters", the base set being "the tunnel parameters that were passed to
/// that template"; "When a template accesses the value of a tunnel parameter
/// by declaring it with xsl:param tunnel="yes", this does not remove the
/// parameter from the base set". One chain through all four calls: a value
/// set at the top reaches the bottom through templates that do not declare
/// it, an overriding value holds below the call that sets it and not beside
/// it, and a call with no tunnel parameter of its own passes the set on as it
/// is.
#[test]
fn tunnel_parameters_pass_through_every_kind_of_template_call() {
    let imported = r#"<xsl:stylesheet version="2.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform">
          <xsl:template match="i">
            <xsl:param name="t" tunnel="yes"/>
            <xsl:param name="u" tunnel="yes"/>
            <xsl:param name="v" tunnel="yes"/>
            <xsl:param name="w" tunnel="yes" select="'w-default'"/>
            <imported t="{$t}" u="{$u}" v="{$v}" w="{$w}"/>
          </xsl:template>
        </xsl:stylesheet>"#;
    let main = sheet(
        r#"<xsl:import href="imp.xsl"/>
           <xsl:template match="/">
             <out><xsl:apply-templates select="doc">
               <xsl:with-param name="t" select="'t-root'" tunnel="yes"/>
               <xsl:with-param name="u" select="'u-root'" tunnel="yes"/>
             </xsl:apply-templates></out>
           </xsl:template>
           <xsl:template match="doc">
             <doc>
               <xsl:call-template name="named"/>
               <xsl:call-template name="named">
                 <xsl:with-param name="t" select="'t-call'" tunnel="yes"/>
               </xsl:call-template>
               <xsl:call-template name="named"/>
             </doc>
           </xsl:template>
           <xsl:template name="named">
             <xsl:param name="t" tunnel="yes"/>
             <named t="{$t}"><xsl:apply-templates select="i[1]"/></named>
           </xsl:template>
           <xsl:template match="i" priority="2">
             <xsl:param name="u" tunnel="yes"/>
             <high u="{$u}"><xsl:next-match>
               <xsl:with-param name="v" select="'v-next'" tunnel="yes"/>
             </xsl:next-match></high>
           </xsl:template>
           <xsl:template match="i" priority="1">
             <xsl:param name="t" tunnel="yes"/>
             <xsl:param name="v" tunnel="yes"/>
             <low t="{$t}" v="{$v}"><xsl:apply-imports/></low>
           </xsl:template>"#,
    );
    let level = |t: &str| {
        format!(
            r#"<named t="{t}"><high u="u-root"><low t="{t}" v="v-next"><imported t="{t}" u="u-root" v="v-next" w="w-default"/></low></high></named>"#
        )
    };
    assert_eq!(
        transform_with(&[("file:///dc/imp.xsl", imported)], &main, THREE).unwrap(),
        format!(
            "<out><doc>{}{}{}</doc></out>",
            level("t-root"),
            level("t-call"),
            level("t-root")
        )
    );
}

/// §6.1: each item `xsl:apply-templates` selects is processed with its own
/// focus — "the context item is the node being processed, the context
/// position is the position of this node within the sorted sequence, and the
/// context size is the size of that sequence" — and its own current template
/// rule (§6.7), whether a declared rule or the built-in rule (§6.6) handles
/// it; the mode and the parameters are the same for every item. Items handled
/// by declared rules and by built-in rules alternate here, and each declared
/// rule's `xsl:next-match` starts from that item's rule.
#[test]
fn each_item_apply_templates_selects_has_its_own_focus_and_rule() {
    let s = sheet(
        r##"<xsl:template match="/">
             <out><xsl:apply-templates select="doc/node()" mode="m">
               <xsl:with-param name="p" select="'P'"/>
             </xsl:apply-templates></out>
           </xsl:template>
           <xsl:template match="a" mode="m" priority="2">
             <xsl:param name="p"/>
             <a pos="{position()}" last="{last()}" cur="{current()}" p="{$p}"><xsl:next-match/></a>
           </xsl:template>
           <xsl:template match="a" mode="m" priority="1"><low v="{.}"/></xsl:template>
           <xsl:template match="b" mode="m">
             <xsl:param name="p"/>
             <b pos="{position()}" p="{$p}"><xsl:apply-templates mode="#current"/></b>
           </xsl:template>"##,
    );
    assert_eq!(
        transform(&s, "<doc><a>1</a>t<b>2</b><a>3</a><!--c--></doc>").unwrap(),
        r#"<out><a pos="1" last="5" cur="1" p="P"><low v="1"/></a>t<b pos="3" p="P">2</b><a pos="4" last="5" cur="3" p="P"><low v="3"/></a></out>"#
    );
}

/// `current()` is the focus of the innermost *instruction*, which is what
/// makes it differ from `.` inside a predicate (§16.6.2).
#[test]
fn current_is_the_instruction_focus_not_the_predicate_focus() {
    let s = sheet(
        r#"<xsl:template match="/"><out><xsl:for-each select="doc/i">
             <at v="{.}" picked="{../i[. = current()]/name()}"/>
           </xsl:for-each></out></xsl:template>"#,
    );
    assert_eq!(
        transform(&s, THREE).unwrap(),
        r#"<out><at v="a" picked="i"/><at v="b" picked="i"/><at v="c" picked="i"/></out>"#
    );
}

// ═══ evaluations inside evaluations ═══════════════════════════════════════
//
// An expression can start the evaluation of another before it ends: a call of
// a stylesheet function (§10.3) evaluates the function's body, `key()` builds
// its index by evaluating the `use` expression on every node it matches
// (§16.3.1), a pattern predicate is evaluated when a rule is chosen (§5.5.4),
// and a global variable is evaluated when it is first read (§9.5). Each of
// these evaluations has its own focus and its own variables (§5.4.3), and
// what the inner one does reaches the outer one only as its value or error.

/// A stylesheet with the `xs` and `f` (`urn:f`) namespaces bound, for the
/// tests of evaluations inside evaluations.
fn sheet_with_functions(body: &str) -> String {
    format!(
        r#"<xsl:stylesheet version="2.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform"
             xmlns:xs="http://www.w3.org/2001/XMLSchema" xmlns:f="urn:f"
             exclude-result-prefixes="xs f">{body}</xsl:stylesheet>"#
    )
}

/// A function called from inside a function (§10.3.1: "the only variables
/// that are in scope [in the function body] are the parameters of the
/// function and global variables"): each call sees its own arguments and its
/// own local variables, also when the inner call is made from a predicate or a
/// `for` expression of the outer one and both bind a variable of one name, and
/// the caller's variables are its own again after the call returns.
#[test]
fn a_function_called_from_a_function_sees_only_its_own_variables() {
    let s = sheet_with_functions(
        r#"<xsl:function name="f:inner">
             <xsl:param name="p"/>
             <xsl:variable name="v" select="concat('[', $p, ']')"/>
             <xsl:sequence select="string-join(for $p in ($v, 'x') return $p, '')"/>
           </xsl:function>
           <xsl:function name="f:outer">
             <xsl:param name="p"/>
             <xsl:variable name="v" select="$p * 10"/>
             <xsl:sequence select="concat(f:inner($p + 1), $v, (1 to 3)[f:inner(.) = concat('[', $p, ']x')], f:inner($v), $p)"/>
           </xsl:function>
           <xsl:template match="/">
             <xsl:variable name="p" select="7"/>
             <xsl:variable name="v" select="'outer'"/>
             <out a="{f:outer(1)}" b="{$p, $v}" c="{for $i in (1, 2) return f:outer($i)}" d="{$p, $v}"/>
           </xsl:template>"#,
    );
    assert_eq!(
        transform(&s, THREE).unwrap(),
        r#"<out a="[2]x101[10]x1" b="7 outer" c="[2]x101[10]x1 [3]x202[20]x2" d="7 outer"/>"#
    );
}

/// `key()` called in a predicate inside a stylesheet function, with a `use`
/// expression that itself calls a stylesheet function: the index is built
/// (§16.3.1: the `use` expression is evaluated "with the node as the context
/// item") from inside three levels of evaluation, and the predicate's focus
/// and the function's parameters are those of the level that reads them.
#[test]
fn a_key_in_a_predicate_inside_a_function_builds_from_inside_the_evaluation() {
    let s = sheet_with_functions(
        r#"<xsl:key name="k" match="i" use="f:norm(@g)"/>
           <xsl:function name="f:norm"><xsl:param name="g"/><xsl:sequence select="upper-case($g)"/></xsl:function>
           <xsl:function name="f:sum">
             <xsl:param name="doc"/>
             <xsl:param name="g"/>
             <xsl:sequence select="sum($doc//i[. intersect key('k', f:norm($g), $doc)][@v != $g]/@v)"/>
           </xsl:function>
           <xsl:template match="/">
             <out><xsl:for-each select="doc/i"><s g="{@g}" sum="{f:sum(/, @g)}" pos="{position()}"/></xsl:for-each></out>
           </xsl:template>"#,
    );
    assert_eq!(
        transform(
            &s,
            r#"<doc><i g="a" v="1"/><i g="b" v="2"/><i g="A" v="3"/><i g="b" v="b"/></doc>"#
        )
        .unwrap(),
        r#"<out><s g="a" sum="4" pos="1"/><s g="b" sum="2" pos="2"/><s g="A" sum="4" pos="3"/><s g="b" sum="2" pos="4"/></out>"#
    );
}

/// A global variable read for the first time inside a nested evaluation — a
/// predicate inside a stylesheet function — is evaluated then (§9.5: "the
/// value of a global variable is computed … on first use"), with its own focus,
/// the root of the principal source document (§9.1), whatever the focus of the
/// evaluation that reads it; and its value, which itself needs a key and a
/// function call, is the same at every later read.
#[test]
fn a_global_first_read_inside_a_nested_evaluation_has_its_own_focus() {
    let s = sheet_with_functions(
        r#"<xsl:key name="k" match="i" use="@g"/>
           <xsl:variable name="limit" select="f:twice(sum(key('k', 'a')/@v)) - count(i)"/>
           <xsl:function name="f:twice"><xsl:param name="n"/><xsl:sequence select="2 * $n"/></xsl:function>
           <xsl:function name="f:below">
             <xsl:param name="items"/>
             <xsl:sequence select="$items[number(@v) &lt; $limit]/@v"/>
           </xsl:function>
           <xsl:template match="/">
             <out><xsl:for-each select="doc/i[@g = 'b']">
               <x below="{f:below(../i)}" limit="{$limit}" name="{name()}"/>
             </xsl:for-each></out>
           </xsl:template>"#,
    );
    // `key('k', 'a')` sums 1 + 3 = 4; the global's focus is the document node,
    // which has no `i` child, so `count(i)` is 0 and the limit is 8.
    assert_eq!(
        transform(
            &s,
            r#"<doc><i g="a" v="1"/><i g="b" v="9"/><i g="a" v="3"/><i g="b" v="7"/></doc>"#
        )
        .unwrap(),
        r#"<out><x below="1 3 7" limit="8" name="i"/><x below="1 3 7" limit="8" name="i"/></out>"#
    );
}

/// The variables of one evaluation are not visible in the next: an
/// expression evaluated once per item sees the value its own item bound, a
/// template parameter supplied for one call and not for the next takes its
/// default in the second (§10.1.1), and a `for` variable of an inner
/// evaluation leaves nothing behind in the outer one.
#[test]
fn the_variables_of_one_evaluation_are_not_visible_in_the_next() {
    let s = sheet_with_functions(
        r#"<xsl:function name="f:list"><xsl:param name="n"/><xsl:sequence select="for $x in 1 to $n return $x * 10"/></xsl:function>
           <xsl:template name="t">
             <xsl:param name="opt" select="()"/>
             <xsl:param name="x" select="'none'"/>
             <t opt="{if (empty($opt)) then 'empty' else $opt}" x="{$x}"/>
           </xsl:template>
           <xsl:template match="/">
             <out><xsl:for-each select="doc/i">
               <xsl:variable name="v" select="string(.)"/>
               <i v="{$v}" list="{f:list(position())}" x="{for $x in ($v, 'y') return $x}"/>
               <xsl:choose>
                 <xsl:when test="position() mod 2 = 1">
                   <xsl:call-template name="t"><xsl:with-param name="opt" select="$v"/></xsl:call-template>
                 </xsl:when>
                 <xsl:otherwise><xsl:call-template name="t"/></xsl:otherwise>
               </xsl:choose>
             </xsl:for-each></out>
           </xsl:template>"#,
    );
    assert_eq!(
        transform(&s, THREE).unwrap(),
        concat!(
            r#"<out><i v="a" list="10" x="a y"/><t opt="a" x="none"/>"#,
            r#"<i v="b" list="10 20" x="b y"/><t opt="empty" x="none"/>"#,
            r#"<i v="c" list="10 20 30" x="c y"/><t opt="c" x="none"/></out>"#
        )
    );
}

/// An error raised in a nested evaluation reaches the run with the code it
/// was raised with, however deep it is raised: `fn:error` with a QName of the
/// stylesheet's (its local name is the code), a dynamic error of an operator
/// (F&O §6.2.4: `idiv` by zero is FOAR0001), a type error of a function's
/// result (§10.3.1, XTTE0780), and a circular global variable read from inside
/// a function (§9.8, XTDE0640) — each from a function called in a predicate of
/// a function called from a template.
#[test]
fn an_error_in_a_nested_evaluation_keeps_its_code() {
    for (raise, code) in [
        ("error(QName('urn:e', 'e:deep'), 'why')", "deep"),
        ("1 idiv (count($n) - count($n))", "FOAR0001"),
        ("f:not-an-integer()", "XTTE0780"),
        ("$circular", "XTDE0640"),
    ] {
        let s = sheet_with_functions(&format!(
            r#"<xsl:variable name="circular" select="f:read-circular()"/>
               <xsl:function name="f:read-circular"><xsl:sequence select="$circular"/></xsl:function>
               <xsl:function name="f:not-an-integer" as="xs:integer"><xsl:sequence select="'x'"/></xsl:function>
               <xsl:function name="f:raise" xmlns:e="urn:e"><xsl:param name="n"/><xsl:sequence select="{raise}"/></xsl:function>
               <xsl:function name="f:outer"><xsl:param name="n"/><xsl:sequence select="$n[f:raise($n)]"/></xsl:function>
               <xsl:template match="/"><out><xsl:value-of select="f:outer(doc/i)"/></out></xsl:template>"#
        ));
        match transform(&s, THREE) {
            Err(e) => assert_eq!(e.code, code, "{raise}: {e}"),
            Ok(out) => panic!("{raise}: the run produced {out} instead of the error"),
        }
    }
}

/// A dynamic error in a pattern predicate is recovered from by treating the
/// pattern as not matching (§5.5.4: "the optional recovery action is to treat
/// the pattern as not matching"), and the run goes on evaluating: here the
/// error is raised two function calls deep for every second node, and the
/// evaluations after each recovery — the next candidate's predicate, the
/// chosen rule's body, a nested function call in it — give the results they
/// give when nothing failed.
#[test]
fn evaluation_goes_on_after_an_error_in_a_nested_evaluation_is_recovered() {
    let s = sheet_with_functions(
        r#"<xsl:function name="f:check"><xsl:param name="n"/><xsl:sequence select="if ($n mod 2 = 0) then 1 idiv 0 else true()"/></xsl:function>
           <xsl:function name="f:pos"><xsl:param name="i"/><xsl:sequence select="f:check(count($i/preceding-sibling::i) + 1)"/></xsl:function>
           <xsl:function name="f:label"><xsl:param name="i"/><xsl:sequence select="concat(name($i), ':', string($i))"/></xsl:function>
           <xsl:template match="/"><out><xsl:apply-templates select="doc/i"/></out></xsl:template>
           <xsl:template match="i[f:pos(.)]" priority="2"><ok l="{f:label(.)}" p="{position()}"/></xsl:template>
           <xsl:template match="i"><fallback l="{f:label(.)}" p="{position()}"/></xsl:template>"#,
    );
    assert_eq!(
        transform(&s, THREE).unwrap(),
        r#"<out><ok l="i:a" p="1"/><fallback l="i:b" p="2"/><ok l="i:c" p="3"/></out>"#
    );
}
