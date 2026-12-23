//! Simple content (§5.7.2), attribute value templates (§5.6) and the
//! document an `xsl:message` builds (§17).

use std::borrow::Cow;
use std::fmt::Write as _;

use xsd_schema::document::BufferDocumentOptions;
use xsd_schema::navigator::{DomNavigator, DomNodeType};
use xsd_schema::types::value::{XmlAtomicValue, XmlValue, XmlValueKind};
use xsd_schema::validation::validate_simple_type;
use xsd_schema::xpath::functions::{atomize_sequence, XPathValue};
use xsd_schema::xpath::XmlItem;

use super::context::XsltContext;
use super::validate::Validating;
use super::{Frame, Transformation};
use crate::error::XsltError;
use crate::model::*;
use crate::receiver::{
    Boundary, ComplexContentNormalizer, CopyValidation, Name, Nav, Receiver, ResultBuilder,
};

impl<'a, 't> Transformation<'a, 't> {
    /// §5.6: the effective value of an attribute value template.
    pub(super) fn avt(
        &self,
        avt: &Avt,
        frame: &Frame<'t>,
        cx: &XsltContext<'t>,
    ) -> Result<String, XsltError> {
        self.avt_text(avt, frame, cx).map(Cow::into_owned)
    }

    /// [`avt`](Self::avt), borrowed from the stylesheet when the template has no
    /// expression. Every part is written into one string.
    pub(super) fn avt_text<'v>(
        &self,
        avt: &'v Avt,
        frame: &Frame<'t>,
        cx: &XsltContext<'t>,
    ) -> Result<Cow<'v, str>, XsltError> {
        if let Some(text) = avt.as_literal() {
            return Ok(Cow::Borrowed(text));
        }
        let mut out = String::new();
        for part in &avt.parts {
            match part {
                AvtPart::Literal(text) => out.push_str(text),
                AvtPart::Expr(id) => {
                    let value = self.eval_expr(*id, frame, cx)?;
                    if avt.first_item_only {
                        // §9.10 row 6, §5.6: "After atomizing the result of the
                        // expression, all items other than the first item in
                        // the resulting sequence are discarded … If the
                        // atomized sequence is empty, the result is a
                        // zero-length string."
                        let atoms = atomize_sequence(value).map_err(|e| self.xpath_error(e))?;
                        if let Some(first) = atoms.first() {
                            push_value_string(&mut out, first);
                        }
                    } else {
                        // §5.6: "This conversion is done using the rules given
                        // in 5.7.2 Constructing Simple Content" — "the separator
                        // is a single space character".
                        self.push_simple_content(value, " ", &mut out)?;
                    }
                }
            }
        }
        Ok(Cow::Owned(out))
    }

    /// §5.7.2 over the value of an expression, appended to `out`: the strings of
    /// steps 1–4, joined by `separator` (step 5).
    ///
    /// > 1. Zero-length text nodes in the sequence are discarded.
    /// > 2. Adjacent text nodes in the sequence are merged into a single text
    /// >    node.
    /// > 3. The sequence is atomized.
    /// > 4. Every value in the atomized sequence is cast to a string.
    ///
    /// So a run of adjacent text nodes is one string, never separated
    /// (`avt-1205`: a function returning the text nodes `[`, `0`, `]` makes
    /// `[0]`, not `[ 0 ]`), and every other item is atomized on its own. An
    /// item whose typed value is certainly its string value (an untyped node,
    /// a string-like or other single atomic value) is written as it is; every
    /// other item is atomized by the engine (`atomize_sequence`).
    pub(super) fn push_simple_content(
        &self,
        value: XPathValue<Nav<'t>>,
        separator: &str,
        out: &mut String,
    ) -> Result<(), XsltError> {
        let mut join = Joining::default();
        match value {
            XPathValue::Empty => {}
            XPathValue::Item(item) => self.push_simple_item(item, separator, &mut join, out)?,
            XPathValue::Sequence(items) => {
                for item in items {
                    self.push_simple_item(item, separator, &mut join, out)?;
                }
            }
        }
        Ok(())
    }

    /// One item of [`push_simple_content`](Self::push_simple_content).
    fn push_simple_item(
        &self,
        item: XmlItem<Nav<'t>>,
        separator: &str,
        join: &mut Joining,
        out: &mut String,
    ) -> Result<(), XsltError> {
        match &item {
            XmlItem::Node(nav) if nav.node_type().is_text_like() => {
                join.text(out, separator, &nav.value_ref());
                return Ok(());
            }
            XmlItem::Node(nav) if is_untyped(nav) => {
                join.begin(out, separator);
                out.push_str(&nav.value_ref());
                return Ok(());
            }
            XmlItem::Atomic(value) if is_single_atom(value) => {
                join.begin(out, separator);
                push_value_string(out, value);
                return Ok(());
            }
            _ => {}
        }
        // Step 3 by the engine: a typed node's typed value (one value per item
        // of a list type, none for a nilled element, FOTY0012 for element-only
        // content). The item ends the text before it even when it atomizes to
        // nothing: text nodes with an item between them are not adjacent.
        let atoms =
            atomize_sequence(XPathValue::from_item(item)).map_err(|e| self.xpath_error(e))?;
        join.end_text();
        for atom in &atoms {
            join.begin(out, separator);
            push_value_string(out, atom);
        }
        Ok(())
    }

    /// §5.7.2 Constructing Simple Content: the string of `value`, passed to
    /// `consume`.
    ///
    /// A `select` that gives one item whose typed value is certainly its string
    /// value lends that string (`DomNavigator::value_ref`); otherwise the
    /// strings are written into one buffer.
    ///
    /// Never inlined: there is one instance per `consume` closure, and each
    /// inlined into its caller would add its locals to the caller's frame.
    #[allow(clippy::too_many_arguments)]
    #[inline(never)]
    pub(super) fn simple_content<R>(
        &self,
        value: &ValueSource,
        separator: Option<&str>,
        frame: &mut Frame<'t>,
        cx: &XsltContext<'t>,
        first_item_only: bool,
        default: SimpleDefault,
        consume: impl FnOnce(&str) -> Result<R, XsltError>,
    ) -> Result<R, XsltError> {
        let separator = separator.unwrap_or(default.text());
        match value {
            ValueSource::Select(id) => {
                // An expression reaches no instruction that reads the output
                // state (only `xsl:result-document` does, `results.rs`): a
                // stylesheet function or a key specifier starts from an empty
                // context. So the focus is not copied into temporary output
                // state here.
                let value = self.eval_expr(*id, frame, cx)?;
                if first_item_only {
                    // §11.4.3, §9.10 row 5: "all items in the atomized result
                    // sequence other than the first are ignored" — the first
                    // item atomized, as an XSLT 1.0 processor took the string
                    // value of the first node (so two text nodes of the
                    // sequence are not merged first).
                    let atoms = atomize_sequence(value).map_err(|e| self.xpath_error(e))?;
                    let mut text = String::new();
                    if let Some(first) = atoms.first() {
                        push_value_string(&mut text, first);
                    }
                    return consume(&text);
                }
                if let XPathValue::Item(item) = &value {
                    if let Some(text) = single_item_string(item) {
                        return consume(&text);
                    }
                }
                let mut text = String::new();
                self.push_simple_content(value, separator, &mut text)?;
                consume(&text)
            }
            ValueSource::Content(body) => {
                // §19.1: "xsl:attribute, xsl:comment, xsl:processing-instruction,
                // xsl:namespace, xsl:value-of … always evaluate the instructions in
                // their contained sequence constructor in temporary output state."
                let cx = &*cx.temporary_output();
                let mut collector = SimpleContentCollector::new(self, separator);
                self.eval_body(body, frame, cx, &mut collector)?;
                consume(&collector.finish())
            }
        }
    }

    /// The document an `xsl:message` builds, serialized (§17).
    ///
    /// The `select` attribute behaves as an `xsl:copy-of` prepended to the
    /// sequence constructor, so both together make one document.
    pub(super) fn message_content(
        &self,
        select: Option<ExprId>,
        body: &Body,
        frame: &mut Frame<'t>,
        cx: &XsltContext<'t>,
    ) -> Result<String, XsltError> {
        let (arena, names) = {
            let store = self.store.borrow();
            (store.arena(), store.names())
        };
        // §19.1: "… and xsl:message always evaluate the instructions in their
        // contained sequence constructor in temporary output state."
        let cx = &*cx.temporary_output();
        // The elements of the message are constructed like any others: a `strict` one is
        // validated (§19.2.1.1).
        let builder = ResultBuilder::new(arena, names, self.schema_set)?;
        let mut out = ComplexContentNormalizer::new(self.validating(builder));
        out.start_document()?;
        if let Some(id) = select {
            let value = self.eval_expr(id, frame, cx)?;
            for item in value.into_vec() {
                out.append_item(&item)?;
            }
        }
        self.eval_body(body, frame, cx, &mut out)?;
        out.end_document()?;
        let doc = out.into_inner().into_inner().finish()?;
        let doc = self.store.borrow().keep(doc);
        crate::receiver::serialize_document(doc)
    }
}

/// The default separator §5.7.2 gives an instruction.
#[derive(Clone, Copy)]
pub enum SimpleDefault {
    /// A single space — what a `select` attribute and an AVT use.
    Space,
    /// A zero-length string — what a sequence constructor uses.
    Empty,
}

impl SimpleDefault {
    pub(super) fn of(value: &ValueSource) -> Self {
        match value {
            ValueSource::Select(_) => SimpleDefault::Space,
            ValueSource::Content(_) => SimpleDefault::Empty,
        }
    }

    fn text(self) -> &'static str {
        match self {
            SimpleDefault::Space => " ",
            SimpleDefault::Empty => "",
        }
    }
}

/// Steps 1, 2 and 5 of §5.7.2 as the strings arrive, written into one buffer:
/// a separator before every string but the first; a run of text nodes is one
/// string, which a zero-length piece neither starts nor ends, and which is
/// discarded as a whole when every piece of it is zero-length.
#[derive(Default)]
struct Joining {
    /// Whether a string has been written.
    started: bool,
    /// Whether the last string written is a run of text nodes still open.
    in_text: bool,
}

impl Joining {
    /// Starts a string that is not text: ends the text run before it.
    fn begin(&mut self, out: &mut String, separator: &str) {
        self.in_text = false;
        if self.started {
            out.push_str(separator);
        }
        self.started = true;
    }

    /// A text node: continues the open run, or starts one if it is not
    /// zero-length.
    fn text(&mut self, out: &mut String, separator: &str, text: &str) {
        if text.is_empty() {
            return;
        }
        if !self.in_text {
            self.begin(out, separator);
            self.in_text = true;
        }
        out.push_str(text);
    }

    /// An item that is not a text node and contributes no string: the text run
    /// before it ends all the same.
    fn end_text(&mut self) {
        self.in_text = false;
    }
}

/// Whether the typed value of `nav` is certainly its string value: a node
/// with no type annotation that is not nilled. The navigator's typed value is
/// then `TypedValue::Untyped`, which atomizes to the string value, as
/// `xs:untypedAtomic` or (a comment, a processing instruction, a namespace
/// node; XPath 2.0 §I.2) as `xs:string`. A node of a validated tree that has
/// an annotation, `xs:untypedAtomic` and `xs:untyped` included, is atomized by
/// the engine.
pub(super) fn is_untyped(nav: &Nav<'_>) -> bool {
    nav.schema_binding().is_none() && !nav.is_nilled()
}

/// Whether atomizing `value` gives `value` itself: an atomic value, not a list
/// (which atomizes to its members) or a union (to its member's value).
fn is_single_atom(value: &XmlValue) -> bool {
    matches!(
        value.value,
        XmlValueKind::Atomic(_) | XmlValueKind::UntypedAtomic(_)
    )
}

/// Appends `XmlValue::to_string_value` of `value` to `out` (§5.7.2 step 4,
/// "cast to a string"), without a string of its own.
fn push_value_string(out: &mut String, value: &XmlValue) {
    match &value.value {
        XmlValueKind::Atomic(atom) => {
            let _ = write!(out, "{atom}");
        }
        XmlValueKind::UntypedAtomic(text) => out.push_str(text),
        XmlValueKind::Union(inner) => push_value_string(out, inner),
        XmlValueKind::List { items, .. } => {
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(' ');
                }
                push_value_string(out, item);
            }
        }
    }
}

/// The string §5.7.2 makes of one item, when no atomization by the engine is
/// needed: a text node's or an untyped node's string value, borrowed where the
/// navigator lends it, and an atomic value's string.
fn single_item_string<'v>(item: &'v XmlItem<Nav<'_>>) -> Option<Cow<'v, str>> {
    match item {
        XmlItem::Node(nav) if nav.node_type().is_text_like() || is_untyped(nav) => {
            Some(nav.value_ref())
        }
        XmlItem::Atomic(value) => match &value.value {
            XmlValueKind::UntypedAtomic(text) => Some(Cow::Borrowed(text)),
            XmlValueKind::Atomic(XmlAtomicValue::String(text)) => Some(Cow::Borrowed(text)),
            XmlValueKind::Atomic(atom) => Some(Cow::Owned(atom.to_string())),
            _ => None,
        },
        XmlItem::Node(_) => None,
    }
}

/// Collects the result of a sequence constructor that feeds simple content
/// (§5.7.2).
///
/// > 1. Zero-length text nodes in the sequence are discarded.
/// > 2. Adjacent text nodes in the sequence are merged into a single text node.
/// > 3. The sequence is atomized.
/// > 4. Every value in the atomized sequence is cast to a string.
/// > 5. The strings within the resulting sequence are concatenated, with a
/// >    (possibly zero-length) separator inserted between successive strings.
///
/// So the distinction the rules turn on is text node versus everything else:
/// adjacent text nodes merge into one string and are never separated, while
/// every other item is one string of its own. An element or document node the
/// sequence constructor *builds* is one item too, and step 3 atomizes it: such a
/// node is therefore built for real, through the same pipeline every other tree
/// of the transformation goes through — the [`ComplexContentNormalizer`] (§5.7.1:
/// adjacent atomic values joined by spaces) and the validating receiver, so a
/// `strict` element is validated (§19.2.1.1) — and what it contributes is
/// its typed value, each atomic value cast to a string (`xsl-document-0601`): an
/// untyped node's string value, a validated element's value of its type — one
/// string per item of a list type, an element default it took included (a node
/// whose typed value is undefined, an element of element-only content, is
/// FOTY0012). A node that already exists, sequenced into the content, is
/// atomized the same way — its typed value, as through `select`
/// (`Transformation::push_simple_content`) —, and a copy (`xsl:copy-of`, untyped:
/// `validation="strip"`) contributes its string value. A parentless attribute
/// atomizes to its typed value — the value of the type `xsl:attribute`
/// validated it to, one string per item of a list type — or, unvalidated, to
/// its string value; a namespace node to its URI (`namespace-2602`). Every
/// item that is not a text node ends the text before it, even when it atomizes
/// to nothing (`push_atoms`).
struct SimpleContentCollector<'r, 'a, 't> {
    run: &'r Transformation<'a, 't>,
    /// The strings so far, joined (step 5).
    text: String,
    separator: &'r str,
    join: Joining,
    /// The element or document node being built at the top level, if any.
    nested: Option<ComplexContentNormalizer<'t, Validating<'r, 't>>>,
    /// Whether that node is a document node.
    document: bool,
    /// How many containers of the nested node are open.
    depth: usize,
    /// The boundary announced for the next top-level node, before it is opened.
    pending_boundary: Option<Boundary>,
}

impl<'r, 'a, 't> SimpleContentCollector<'r, 'a, 't> {
    fn new(run: &'r Transformation<'a, 't>, separator: &'r str) -> Self {
        Self {
            run,
            text: String::new(),
            separator,
            join: Joining::default(),
            nested: None,
            document: false,
            depth: 0,
            pending_boundary: None,
        }
    }

    /// A text node's string: merged with the text before it (steps 1 and 2).
    fn push_text(&mut self, s: &str) {
        self.join.text(&mut self.text, self.separator, s);
    }

    /// The string of an item that is not a text node.
    fn push_atomic(&mut self, s: &str) {
        self.join.begin(&mut self.text, self.separator);
        self.text.push_str(s);
    }

    /// Contributes what a non-text item atomized to (§5.7.2 steps 3 and 4). The item ends the
    /// text before it even when it atomizes to nothing (a nilled element, an empty list, empty
    /// content): "Adjacent text nodes in the sequence are merged" — and text nodes with an item
    /// between them are not adjacent.
    fn push_atoms(&mut self, atoms: Vec<XmlValue>) {
        self.join.end_text();
        for atom in &atoms {
            self.join.begin(&mut self.text, self.separator);
            push_value_string(&mut self.text, atom);
        }
    }

    fn finish(self) -> String {
        self.text
    }

    /// Opens a node built at the top level: an element (`document = false`)
    /// or a document node.
    fn open(&mut self, document: bool) -> Result<(), XsltError> {
        let options = if document {
            BufferDocumentOptions::default()
        } else {
            BufferDocumentOptions::fragment()
        };
        let (arena, names) = {
            let store = self.run.store.borrow();
            (store.arena(), store.names())
        };
        let builder = ResultBuilder::with_options(arena, names, self.run.schema_set, options)?;
        let mut nested = ComplexContentNormalizer::new(self.run.validating(builder));
        if let Some(boundary) = self.pending_boundary.take() {
            nested.validation_boundary(boundary)?;
        }
        self.nested = Some(nested);
        self.document = document;
        Ok(())
    }

    /// Closes the top-level node and contributes its atomized value (§5.7.2 steps 3 and 4).
    fn close(&mut self) -> Result<(), XsltError> {
        let Some(nested) = self.nested.take() else {
            return Ok(());
        };
        let doc = nested.into_inner().into_inner().finish()?;
        let mut node = doc.create_navigator();
        // An element is built in a fragment, under its root.
        if !self.document && !node.move_to_first_child() {
            return Err(XsltError::internal(
                "simple content: the element was not built",
            ));
        }
        let atoms = atomize_sequence(XPathValue::from_item(XmlItem::Node(node)))
            .map_err(|e| self.run.xpath_error(e))?;
        self.push_atoms(atoms);
        Ok(())
    }

    fn nested(
        &mut self,
    ) -> Result<&mut ComplexContentNormalizer<'t, Validating<'r, 't>>, XsltError> {
        self.nested
            .as_mut()
            .ok_or_else(|| XsltError::internal("simple content: no node is open"))
    }
}

impl<'t> Receiver<'t> for SimpleContentCollector<'_, '_, 't> {
    fn validation_boundary(&mut self, boundary: Boundary) -> Result<(), XsltError> {
        if self.depth > 0 {
            return self.nested()?.validation_boundary(boundary);
        }
        self.pending_boundary = Some(boundary);
        Ok(())
    }
    fn start_document(&mut self) -> Result<(), XsltError> {
        if self.depth == 0 {
            self.open(true)?;
        }
        self.depth += 1;
        self.nested()?.start_document()
    }
    fn end_document(&mut self) -> Result<(), XsltError> {
        if self.depth == 0 {
            return Ok(());
        }
        self.nested()?.end_document()?;
        self.depth -= 1;
        if self.depth == 0 {
            self.close()?;
        }
        Ok(())
    }
    fn start_element(
        &mut self,
        name: &Name,
        binding: Option<xsd_schema::document::NodeSchemaBinding>,
        nilled: bool,
    ) -> Result<(), XsltError> {
        if self.depth == 0 {
            self.open(false)?;
        }
        self.depth += 1;
        self.nested()?.start_element(name, binding, nilled)
    }
    fn namespace(&mut self, prefix: &str, uri: &str) -> Result<(), XsltError> {
        if self.depth > 0 {
            return self.nested()?.namespace(prefix, uri);
        }
        // A parentless namespace node atomizes to its string value, the URI.
        self.push_atomic(uri);
        Ok(())
    }
    fn attribute(
        &mut self,
        name: &Name,
        value: &str,
        binding: Option<xsd_schema::document::NodeSchemaBinding>,
    ) -> Result<(), XsltError> {
        if self.depth > 0 {
            return self.nested()?.attribute(name, value, binding);
        }
        // A parentless attribute node atomizes to its typed value (§5.7.2 step 3): an attribute
        // `xsl:attribute` validated (`type`, `strict`, `lax`) to the value of its type — one atomic
        // value per item of a list type —, an unvalidated one to its string value.
        let typed = match (binding, self.run.schema_set) {
            (Some(binding), Some(set)) => validate_simple_type(value, binding.type_key, set)
                .ok()
                .map(|result| result.typed_value),
            _ => None,
        };
        match typed {
            Some(typed) => {
                let atoms =
                    atomize_sequence(XPathValue::<Nav<'t>>::from_item(XmlItem::Atomic(typed)))
                        .map_err(|e| self.run.xpath_error(e))?;
                self.push_atoms(atoms);
            }
            None => self.push_atomic(value),
        }
        Ok(())
    }
    fn end_start_tag(&mut self) -> Result<(), XsltError> {
        if self.depth > 0 {
            return self.nested()?.end_start_tag();
        }
        Ok(())
    }
    fn no_inherit_namespaces(&mut self) -> Result<(), XsltError> {
        if self.depth > 0 {
            return self.nested()?.no_inherit_namespaces();
        }
        Ok(())
    }
    fn text(&mut self, s: &str, disable_escaping: bool) -> Result<(), XsltError> {
        if self.depth > 0 {
            return self.nested()?.text(s, disable_escaping);
        }
        self.push_text(s);
        Ok(())
    }
    fn comment(&mut self, s: &str) -> Result<(), XsltError> {
        if self.depth > 0 {
            return self.nested()?.comment(s);
        }
        self.push_atomic(s);
        Ok(())
    }
    fn pi(&mut self, target: &str, data: &str) -> Result<(), XsltError> {
        if self.depth > 0 {
            return self.nested()?.pi(target, data);
        }
        self.push_atomic(data);
        Ok(())
    }
    fn end_element(&mut self) -> Result<(), XsltError> {
        if self.depth == 0 {
            return Err(XsltError::internal("end_element with no element open"));
        }
        self.nested()?.end_element()?;
        self.depth -= 1;
        if self.depth == 0 {
            self.close()?;
        }
        Ok(())
    }
    fn append_item(&mut self, item: &XmlItem<Nav<'t>>) -> Result<(), XsltError> {
        if self.depth > 0 {
            return self.nested()?.append_item(item);
        }
        match item {
            XmlItem::Atomic(value) => {
                // §5.7.2 step 4: "every value in the atomized sequence is
                // cast to a string" — for an xs:QName, its lexical form.
                self.join.begin(&mut self.text, self.separator);
                push_value_string(&mut self.text, value);
            }
            XmlItem::Node(nav) if nav.node_type().is_text_like() => {
                // "Adjacent text nodes in the sequence are merged."
                self.push_text(&nav.value_ref());
            }
            XmlItem::Node(_) => {
                // Step 3: atomized — a typed node contributes its typed value, one string per
                // item, as through `select` (`push_simple_content`).
                let atoms = atomize_sequence(XPathValue::from_item(item.clone()))
                    .map_err(|e| self.run.xpath_error(e))?;
                self.push_atoms(atoms);
            }
        }
        Ok(())
    }
    fn append_copy(
        &mut self,
        item: &XmlItem<Nav<'t>>,
        namespaces: crate::receiver::CopyNamespaces,
        validation: CopyValidation,
    ) -> Result<(), XsltError> {
        if self.depth > 0 {
            return self.nested()?.append_copy(item, namespaces, validation);
        }
        let XmlItem::Node(nav) = item else {
            return self.append_item(item);
        };
        if nav.node_type().is_text_like() {
            return self.append_item(item);
        }
        match (validation, nav.node_type()) {
            // `preserve`: the copy keeps the original's annotation, so it atomizes to the
            // original's typed value — as the original does (`append_item`).
            (CopyValidation::Preserve, _) => self.append_item(item),
            // `strict`, `lax`, `type`: the copy of an element or document node is validated
            // (§19.2.1.1, §19.2.1.2, §19.2.2), so it is built — through the transformation's
            // pipeline, like a node the content constructs — and contributes its typed value; so is
            // one with `type="xs:untyped"` (a document node's structure is still checked, and the
            // untyped copy contributes its string value). (An attribute is validated by the
            // instruction and arrives through `attribute`.)
            (validation, kind @ (DomNodeType::Element | DomNodeType::Root))
                if validation.boundary().is_some() =>
            {
                self.open(kind == DomNodeType::Root)?;
                self.nested()?.copy_selected(nav, namespaces, validation)?;
                self.close()
            }
            // `strip` (and what validation does not apply to): untyped, so the typed value is the
            // string value of the original.
            _ => {
                self.push_atomic(&nav.value_ref());
                Ok(())
            }
        }
    }
}
