# Changelog

All notable changes to this project are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.2.0] - 2026-12-23

This release moves the processor to `xsd-schema` 0.4.1 and Rust 1.88, makes
transformations faster, and frees the memory of a run. Three changes need
attention in a program that upgrades: `CompiledStylesheet::transformation`
takes an `xslt2::Arena` instead of a `bumpalo::Bump`; the implicit timezone of
a transformation that sets none is UTC, not the host's local offset; and a
schema-aware transformation gives the validation verdicts of `xsd-schema` 0.4
(all three under *Changed*). The entries under *Performance* change no result.
Of the XSLT 2.0 cases of the W3C test suite, 5,769 of 5,791 pass with a basic
processor and 6,320 of 6,342 with a schema-aware one
([Conformance](https://github.com/semyonc/xslt2/blob/main/doc/CONFORMANCE.md)).

### Changed

- `CompiledStylesheet::transformation` takes an `xslt2::Arena`, new in this
  version, instead of a `bumpalo::Bump`. The arena owns the trees of a run and
  frees them when it is dropped, which a `Bump` cannot do. Replace
  `bumpalo::Bump::new()` by `xslt2::Arena::new()`, and the type `&'t Bump` by
  `&'t Arena<'t>`. A host that builds a tree itself builds it in `Arena::bump()` (also
  `DocumentStore::arena()`) and gives it to `DocumentStore::insert`.

  The arena is borrowed for as long as it lives, which refuses some programs a
  `Bump` allowed. It cannot be reset, moved or passed to `drop` after a run: to
  free it early, end the block it is declared in. Runs of several stylesheets
  can share an arena only if every stylesheet lives as long as the arena:
  otherwise make one for each run.

- Requires `xsd-schema` 0.4.1 and `regexml-fork` 0.4.1, and with them Rust 1.88
  (was 1.85). `xsd-schema` 0.4 changes some validation verdicts where 0.3
  accepted what XML Schema refuses, or refused what it allows; its
  [upgrade guide](https://github.com/semyonc/xsd-schema/blob/main/doc/UPGRADING_0_4.md)
  lists them. A schema-aware transformation gives those verdicts for its
  schemas, its validated sources and the trees it validates.
- The implicit timezone of a transformation that sets none
  (`TransformOptions::implicit_timezone` left `None`) is UTC. It was the
  host's local offset. It is what `implicit-timezone()` returns, the timezone
  of `current-dateTime()`, and the timezone a date or time without one is
  compared with, in expressions and in sort keys, key values and grouping
  keys. A host that wants its local time computes the offset with its own
  time-zone library and sets the option. The XPath expressions evaluated
  during schema validation (XML Schema 1.1 assertions and type alternatives)
  use UTC as well, and no longer follow the machine's `TZ`.
- Regular expressions, and the character classes `xsl:number` and
  `format-date` use to read a format token, follow Unicode 18.0 (was 15.1).
  A character Unicode 16.0, 17.0 or 18.0 added is a letter or a digit where the
  standard says so, and nine more families of decimal digits number with
  `xsl:number` (Garay, Myanmar Pao, Myanmar Eastern Pwo Karen, Sunuwar, Gurung
  Khema, Kirat Rai, Outlined, Ol Onal, Tolong Siki).
- The `icu-collation` feature is built on ICU4X 2.4 (was 1.5), the line
  `regexml-fork` 0.4 uses, with CLDR 49 data: the UCA collations are those of
  Unicode 18.0 (was 15.1). The `version` parameter of a UCA collation URI
  accepts versions up to 18.0.0. Every parameter and `-u-` keyword honoured
  before is honoured as before, `backwards` included.

### Fixed

- The document trees of a transformation are freed with its arena. The tables
  each tree has on the heap were never freed: a process lost about two bytes
  for each byte of input it transformed, and something for each stylesheet it
  compiled. The `NameTable` still keeps every distinct name, prefix and
  namespace URI it has seen, so a process that runs for a long time over
  documents with ever new names has to renew it: see "Memory of a long-running
  process" in `doc/LIMITS.md`.
- A text node whose value is the zero-length string (`<xsl:text/>`,
  `<xsl:value-of select="''"/>`) is kept as an item of a sequence (XSLT 2.0
  §11.4). It was lost when the sequence became a value: in a variable or
  parameter with `as`, and in the result of a stylesheet function. So
  `<xsl:variable name="v" as="text()"><xsl:text/></xsl:variable>` raised
  XTTE0570, and `count()` of such a value was one short for each such node.
  The node is now counted, matches `text()`, has no parent and atomizes to
  the zero-length string. In the content of a node it is dropped as before
  (§5.7.1, §5.7.2). Eight cases of the W3C suite pass with it
  (`construct-node-018`, `-019`, `-020`, `function-1009`, `match-249`,
  `match-251`, `message-0304`, `select-2303`).

### Performance

- Every result tree and every temporary tree costs at least about 5.6 KB of
  the transformation's arena instead of about 116 KB: `xsd-schema` builds a
  document in pages of 256 nodes instead of 4,096. 1,000 one-element result
  documents use 5.6 MB instead of 115.6 MB, and 10,000 about 56 MB instead of
  1.2 GB.
- Writing a result costs less. The start tags of a final result tree go to the
  tree builder whole, with names interned when the stylesheet is compiled, and
  the serializer writes names and values without copying them first. An
  identity transformation of a 3 MB document takes about 38 % less time from
  parsing to serialized bytes, one that renames elements through template rules
  about 30 % less; a transformation that spends its time in expressions gains
  little.
- `xsl:copy` of an element into a result tree no longer works out a base URI
  the copy does not keep, which took time proportional to the element's depth.
- XPath expressions are evaluated in dynamic contexts kept for the whole
  transformation (`XPathSession`, new in `xsd-schema` 0.4.1), one for each
  level of evaluations inside evaluations (a stylesheet function, a key, a
  pattern predicate, a global variable read for the first time), instead of a
  context built and dropped for each evaluation. The variables an expression
  reads are listed when the stylesheet is compiled, and only those are bound.
  Setting up an evaluation no longer allocates: it allocated once, and four
  times for an expression with a variable in scope. A call of a built-in
  function goes to the XPath engine without a look in the table of stylesheet
  functions first. Per evaluation, `<xsl:if test="true()"/>` costs about 1,452
  instructions instead of 1,765, and `<xsl:if test="$v"/>` about 1,771 instead
  of 3,150. Results are unchanged: every evaluation of a transformation sees
  the same `current-dateTime()` and the same implicit timezone, nested
  evaluations included.
- Simple content and attribute value templates are written into one string.
  `xsl:value-of`, `xsl:attribute`, `xsl:comment`, `xsl:processing-instruction`,
  `xsl:namespace` and the expressions of an attribute value template append
  each string to it with the separator between, instead of building a list of
  strings and joining it. A value that is one untyped node or one atomic value
  is written as it is; a node whose typed value may differ from its string
  value is atomized as before. `<x a="{@sku}"/>` costs about 5,900
  instructions and one allocation per item instead of 8,300 and six, and
  `<xsl:value-of select="@sku"/>` about 5,700 and one instead of 8,700 and
  seven. The transform phase of a workload of template rules and attribute
  value templates takes about 20 % fewer instructions.
- `key()` looks a value up without copying it. The key is found by the parts
  of its expanded name, borrowed from the argument, with no `QName` built; a
  string is looked up by the bytes of its text; a node with no type annotation
  is not atomized first; and when one string is sought under the Unicode
  codepoint collation, the nodes of its entry are returned as they are, already
  in document order, with no sort. `key('prod', @sku)` costs about 4,700 fewer
  instructions and nine fewer allocations per call. `generate-id()` writes its
  identifier into one string: about 1,000 fewer instructions per call. The
  transform phase of a workload of `key()` lookups takes about 27 % fewer
  instructions, and one that groups with `generate-id()` and `key()` (the
  Muenchian method) about 42 % fewer.
- Stylesheet functions cost less to call. A function body, or the content of a
  template or variable with `as`, that is one `xsl:sequence` has the value of
  its `select`, with no collector in between; the dynamic context of a function
  body allocates nothing; and a required type that is `item()`, `node()`,
  `element()`, `element(N)`, `attribute()`, `attribute(N)`,
  `empty-sequence()` or a built-in atomic type, with any occurrence indicator,
  accepts a value that matches it as it is without evaluating `instance of`.
  A call of a function whose body is one `xsl:sequence` costs about 1,500 fewer
  instructions and three fewer allocations; with `as="xs:decimal"` on its
  parameter and result about 5,200 fewer and five fewer, and with
  `as="element(item)*"` about 5,000 fewer and five fewer. The transform phase
  of a workload of stylesheet functions takes about 20 % fewer instructions.
- Calling a template costs less. A template runs in its caller's dynamic
  context unless the call adds a tunnel parameter; the items an
  `xsl:apply-templates` or `xsl:for-each` selects share one context, whose
  focus each item replaces; the parameters of a call are passed on by
  reference, not copied for each item; and `xsl:call-template` finds its
  template, and has its parameters checked, when the stylesheet is compiled.
  An `xsl:call-template` costs about 650 fewer instructions, with one
  parameter about 1,200 fewer and one allocation fewer; an
  `xsl:apply-templates` costs about 450 fewer for each node, in a named mode
  about 1,300 fewer and two allocations fewer. The transform phase of an
  identity transformation takes about 7.6 % fewer instructions.
- `format-number` analyses a picture once in a run for each decimal format
  it is used with, not at each call, and reads a literal picture and a value of
  one item where they are. A call with a literal picture costs about 5,500
  fewer instructions and eight fewer allocations.
- An XPath expression whose function calls are all to the F&O library is
  evaluated with the XPath engine's own function evaluator, which is where the
  XSLT one sent those calls: the results are the same, and `count`, `exists`
  and `empty` of a path read the nodes without collecting them first. A
  `count()` of a path costs about 50 fewer instructions and no allocation; a
  stylesheet that counts and tests paths takes about 22 % fewer instructions
  and half the allocations in its transform phase.

## [0.1.0] - 2026-10-31

First release: an XSLT 2.0 processor written in Rust, basic and schema-aware
(XSLT 2.0 §21). It compiles stylesheets, runs them over XML documents and
serializes the results. It is built on
[xsd-schema](https://github.com/semyonc/xsd-schema) 0.3, which supplies the
XPath 2.0 engine, the data model, XML Schema 1.0 and 1.1 validation and the
in-memory document.

### XSLT 2.0

- **Stylesheets**: the module graph of `xsl:include` and `xsl:import` with
  import precedence, `use-when`, simplified stylesheet modules, the static
  checks of every XSLT 2.0 element, and the error codes of the specification.
- **Templates**: template rules with the §6.4 default priorities and conflict
  resolution, the built-in rules, modes, `xsl:apply-imports`,
  `xsl:next-match`, named templates, variables and parameters, tunnel
  parameters included.
- **Instructions**: the node constructors, literal result elements, attribute
  sets, attribute value templates, `xsl:copy` and `xsl:copy-of`,
  `xsl:message`, `xsl:sort` and `xsl:perform-sort` with collations,
  `xsl:function`, `xsl:key` with `key()` and the `id()` / `key()` patterns,
  `xsl:for-each-group`, `xsl:analyze-string` with `regex-group()`,
  `xsl:result-document`, and `xsl:number` (every level, the decimal-digit
  families of Unicode, seventeen sequences of consecutive Unicode characters,
  English words and ordinals).
- **Functions**: the XSLT 2.0 function library of §16 on top of the XPath 2.0
  functions, including `format-number` with `xsl:decimal-format`, and
  `format-date`, `format-time` and `format-dateTime` (English, in the Gregorian
  `AD` and `ISO` calendars).
- **Backwards compatibility** (§3.8): a `version="1.0"` stylesheet, module or
  element runs with XPath 1.0 compatibility mode, first-item attribute value
  templates and `xsl:value-of`, and the 1.0 rules for `xsl:number`,
  `xsl:sort` and keys.
- **Forwards compatibility** (§3.9): in a module or element whose version is
  above 2.0, XSLT elements that 2.0 does not allow at the top level are ignored
  with their content, unknown attributes are ignored, an unknown instruction is
  replaced by its `xsl:fallback` children, and an XPath static error is
  reported only if the expression is evaluated.

### Schema-aware processing

- `xsl:import-schema` by location, by namespace or inline, together with the
  host's own schemas, in one caller-owned `SchemaContext`; the schemas of the
  XML and XLink namespaces are built in.
- Imported types in every XPath expression and `as` attribute, and the
  constructor functions of user-defined atomic types.
- Typed source documents (`TransformOptions::source_validation`: skip,
  strict or lax), parsed and validated in one pass, and
  `input-type-annotations`.
- Validation of what the stylesheet constructs: `[xsl:]validation` and
  `[xsl:]type` on literal result elements, `xsl:element`, `xsl:attribute`,
  `xsl:copy`, `xsl:copy-of`, `xsl:document` and `xsl:result-document`,
  `default-validation`, and document-level validation (§19.2).
- Typed patterns: `element(*, T)`, `element(N, T)`, `attribute(…)`,
  `schema-element(N)` with its substitution group, `schema-attribute(N)` and
  `document-node(…)`.
- XML Schema 1.0 by default, as XSLT 2.0 specifies, or XML Schema 1.1
  (`SchemaContextBuilder::xsd_version`).

### Output

- The `xml`, `xhtml`, `html` and `text` output methods, `xsl:output` merged by
  import precedence, character maps and `disable-output-escaping`, in UTF-8,
  UTF-16, US-ASCII and ISO-8859-1.
- Results stay in memory: the primary result and every `xsl:result-document`
  come back in the `Outcome`, and nothing is written to disk.

### API

`Compiler` compiles a stylesheet (`Compiler::new` for a basic processor,
`Compiler::schema_aware` for a schema-aware one) into a `CompiledStylesheet`,
which runs any number of `Transformation`s, each set up by `TransformOptions`,
parameters, an initial template or mode, a resolver and a message sink, and
started from a string, a URI, a document already loaded, or no source at all.
The `Outcome` holds the primary result, the secondary results and the
messages; `CompiledStylesheet::serialize_primary` and `serialize_secondary`
(and their `_to_bytes` forms) serialize them. Stylesheet modules and documents
are read through a `Resolver` (`FileResolver`, the default, or
`MemoryResolver`), errors are `XsltError` with the specification's codes, and
hosts can register collations. `run_on_large_stack` runs a deeply recursive job
on a thread with a large stack. The crate re-exports `xsd_schema` and
`bumpalo`, so it is the only dependency a program needs. See the
[API documentation](https://docs.rs/xslt2).

- A schema-aware compiler reads through the resolver its `SchemaContext` was
  built with, and `MemoryResolver`'s `Debug` output lists its URIs, not their
  texts.
- Deep nesting ends in an error, not in a stack overflow: a run checks its
  stack limit at every instruction as well as at every template and function,
  and a compilation checks the same limit at every instruction and every
  included or imported module, so a deeply nested stylesheet ends in an
  `XSLT2-INTERNAL` error the host can handle. Copying,
  whitespace-stripping and serializing a document need no more stack for a
  deep document than for a shallow one, and compiling nested instructions
  takes time linear in their depth.

### Cargo features and Rust version

- `icu-collation` (off by default) adds the UCA collations
  (`http://www.w3.org/2013/collation/UCA?…`) and locale-tailored
  `xsl:sort lang` / `case-order` from ICU4X 1.5; enabling it changes the
  results of `xsl:sort lang` and `case-order`.
- The minimum supported Rust version is 1.85.

### Conformance

On the cases of the W3C XSLT 3.0 test suite that apply to an XSLT 2.0
processor, the basic processor passes 5,762 of 5,792 runnable cases and the
schema-aware processor 6,313 of 6,343 (the figures are in the
[README](https://github.com/semyonc/xslt2/blob/main/README.md#conformance)).
[Conformance](https://github.com/semyonc/xslt2/blob/main/doc/CONFORMANCE.md)
explains every case that does not pass and every exclusion, and
[Limits and untrusted input](https://github.com/semyonc/xslt2/blob/main/doc/LIMITS.md)
what a transformation can read and which resources a host has to bound.

Known issue: `unparsed-text()` ignores its `$encoding` argument and decodes a
resource without a byte order mark or an XML declaration as UTF-8
([Conformance](https://github.com/semyonc/xslt2/blob/main/doc/CONFORMANCE.md#known-bugs-no-test-case-exercises)).

[Unreleased]: https://github.com/semyonc/xslt2/compare/v0.2.0...HEAD
[0.2.0]: https://github.com/semyonc/xslt2/compare/v0.1.0...v0.2.0
[0.1.0]: https://github.com/semyonc/xslt2/releases/tag/v0.1.0
