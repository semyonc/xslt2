//! Evaluating the instruction tree (§11): one `match` over
//! [`InstructionKind`], pushing into a [`Receiver`].

use std::borrow::Cow;

use xsd_schema::navigator::{DomNavigator, DomNodeType, NamespaceAxisScope};
use xsd_schema::xpath::functions::XPathValue;
use xsd_schema::xpath::XmlItem;

use super::content::SimpleDefault;
use super::context::XsltContext;
use super::dispatch::children_of;
use super::{Frame, Message, Transformation};
use crate::error::{codes, XsltError};
use crate::model::*;
use crate::names::{is_ncname, lexical_qname, QName, XML_NS};
use crate::receiver::{
    namespace_nodes_of, Boundary, CopyNamespaces, CopyValidation, Name, Nav, Receiver,
    TemporaryOutputState,
};
use crate::stylesheet::attr_ns;
use crate::whitespace;

impl<'a, 't> Transformation<'a, 't> {
    // ── Instruction evaluation ───────────────────────────────────────────

    pub(super) fn eval_body(
        &self,
        body: &Body,
        frame: &mut Frame<'t>,
        cx: &XsltContext<'t>,
        out: &mut dyn Receiver<'t>,
    ) -> Result<(), XsltError> {
        for instruction in &body.0 {
            self.eval(instruction, frame, cx, out)?;
        }
        Ok(())
    }

    /// The value of a sequence constructor evaluated as a sequence (§5.7: the
    /// "result sequence"), for a construct with an `as` attribute or a
    /// stylesheet function.
    ///
    /// A constructor that is one `xsl:sequence select` has the value of the
    /// `select` (§11.9.1: "The items in the sequence that results from
    /// evaluating the select expression are added to the result sequence"):
    /// it is evaluated as [`Self::eval`] would — after the stack guard, an
    /// error without a location taking the instruction's — without a
    /// collector.
    pub(super) fn sequence_value(
        &self,
        body: &Body,
        frame: &mut Frame<'t>,
        cx: &XsltContext<'t>,
    ) -> Result<XPathValue<Nav<'t>>, XsltError> {
        if let [instruction] = body.0.as_slice() {
            if let InstructionKind::Sequence { select: Some(id) } = &instruction.kind {
                return match self
                    .check_stack()
                    .and_then(|()| self.eval_expr(*id, frame, cx))
                {
                    // The form a collector's result has: one item is an item.
                    Ok(XPathValue::Sequence(items)) if items.len() < 2 => {
                        Ok(XPathValue::from_sequence(items))
                    }
                    Ok(value) => Ok(value),
                    Err(e) => Err(e.or_location(&instruction.location(self.sheet))),
                };
            }
        }
        let mut collector = self.collector();
        self.eval_body(body, frame, cx, &mut collector)?;
        Ok(XPathValue::from_sequence(collector.into_items()))
    }

    /// Evaluates one instruction, after the stack guard
    /// (`TransformOptions::stack_limit`): instructions nest on the host stack
    /// — a literal result element's content, an `xsl:if` body, an
    /// `xsl:variable`'s sequence constructor — with no template invocation in
    /// between, so a body nested deep enough would otherwise overflow it. An
    /// error without a location takes the instruction's.
    fn eval(
        &self,
        instruction: &Instruction,
        frame: &mut Frame<'t>,
        cx: &XsltContext<'t>,
        out: &mut dyn Receiver<'t>,
    ) -> Result<(), XsltError> {
        self.check_stack()
            .and_then(|()| self.eval_inner(instruction, frame, cx, out))
            .map_err(|e| e.or_location(&instruction.location(self.sheet)))
    }

    /// The instructions whose value is simple content (§5.7.2): `xsl:value-of`,
    /// `xsl:attribute`, `xsl:namespace`, `xsl:comment` and
    /// `xsl:processing-instruction`. Out of line, so that their locals and the
    /// `simple_content` calls do not enlarge the frame of
    /// [`Self::eval_inner`], which every level of a recursion through
    /// instructions holds on the host stack (the depth the stack guard allows
    /// depends on it).
    #[inline(never)]
    fn simple_content_instruction(
        &self,
        instruction: &Instruction,
        frame: &mut Frame<'t>,
        cx: &XsltContext<'t>,
        out: &mut dyn Receiver<'t>,
    ) -> Result<(), XsltError> {
        match &instruction.kind {
            InstructionKind::ValueOf {
                value,
                separator,
                first_item_only,
                disable_output_escaping,
            } => {
                let separator = match separator {
                    Some(avt) => Some(self.avt_text(avt, frame, cx)?),
                    None => None,
                };
                self.simple_content(
                    value,
                    separator.as_deref(),
                    frame,
                    cx,
                    *first_item_only,
                    SimpleDefault::of(value),
                    |text| out.text(text, *disable_output_escaping),
                )
            }

            InstructionKind::Attribute {
                name,
                namespace,
                separator,
                validation,
                value,
            } => {
                let lexical = self.avt(name, frame, cx)?;
                let (prefix, local) =
                    lexical_qname(whitespace::trim(&lexical)).ok_or_else(|| {
                        XsltError::new(
                            codes::XTDE0850,
                            format!("{lexical:?} is not a lexical QName"),
                        )
                    })?;
                if namespace.is_none() && whitespace::trim(&lexical) == "xmlns" {
                    return Err(XsltError::new(
                        codes::XTDE0855,
                        "an attribute may not be named xmlns",
                    ));
                }
                let uri = match namespace {
                    Some(avt) => {
                        let uri = self.avt(avt, frame, cx)?;
                        check_namespace_uri(&uri, codes::XTDE0865, self.xsd11())?;
                        uri
                    }
                    None if prefix.is_empty() => String::new(),
                    None => self.static_prefix(instruction, prefix).ok_or_else(|| {
                        XsltError::new(
                            codes::XTDE0860,
                            format!("the prefix {prefix:?} of {lexical:?} is not in scope"),
                        )
                    })?,
                };
                let separator = match separator {
                    Some(avt) => Some(self.avt_text(avt, frame, cx)?),
                    None => None,
                };
                let prefix = if uri.is_empty() { "" } else { prefix };
                let name = Name::qualified(prefix, local, &uri);
                let text = self.simple_content(
                    value,
                    separator.as_deref(),
                    frame,
                    cx,
                    false,
                    SimpleDefault::of(value),
                    |text| Ok(constructed_attribute_value(&name, text.into()).into_owned()),
                )?;
                let (text, binding) = self.validate_attribute(validation, &name, text)?;
                out.attribute(&name, &text, binding)
            }

            InstructionKind::Namespace { name, value } => {
                let prefix = self.avt(name, frame, cx)?;
                let prefix = whitespace::trim(&prefix);
                if prefix == "xmlns" || (!prefix.is_empty() && !is_ncname(prefix)) {
                    return Err(XsltError::new(
                        codes::XTDE0920,
                        format!("{prefix:?} is not a namespace prefix"),
                    ));
                }
                let uri = self.simple_content(
                    value,
                    None,
                    frame,
                    cx,
                    false,
                    SimpleDefault::Space,
                    |uri| Ok(uri.to_string()),
                )?;
                if uri.is_empty() {
                    return Err(XsltError::new(
                        codes::XTDE0930,
                        "xsl:namespace must not produce a zero-length namespace URI",
                    ));
                }
                check_namespace_uri(&uri, codes::XTDE0905, self.xsd11())?;
                if (prefix == "xml") != (uri == XML_NS) {
                    return Err(XsltError::new(
                        codes::XTDE0925,
                        "the prefix xml may only be bound to the XML namespace, and vice versa",
                    ));
                }
                out.namespace(prefix, &uri)
            }

            InstructionKind::Comment { value } => self.simple_content(
                value,
                None,
                frame,
                cx,
                false,
                SimpleDefault::Space,
                |text| out.comment(&repair_comment(text)),
            ),

            InstructionKind::ProcessingInstruction { name, value } => {
                let target = self.avt(name, frame, cx)?;
                let target = whitespace::trim(&target);
                if !is_ncname(target) || target.eq_ignore_ascii_case("xml") {
                    return Err(XsltError::new(
                        codes::XTDE0890,
                        format!("{target:?} is not a processing-instruction target"),
                    ));
                }
                self.simple_content(
                    value,
                    None,
                    frame,
                    cx,
                    false,
                    SimpleDefault::Space,
                    |text| out.pi(target, &repair_pi_data(whitespace::trim_start(text))),
                )
            }
            _ => Err(XsltError::internal(
                "simple_content_instruction called for another instruction",
            )),
        }
    }

    fn eval_inner(
        &self,
        instruction: &Instruction,
        frame: &mut Frame<'t>,
        cx: &XsltContext<'t>,
        out: &mut dyn Receiver<'t>,
    ) -> Result<(), XsltError> {
        match &instruction.kind {
            // §20.2: "if the value is yes, then every character in the text
            // node generated by evaluating the xsl:value-of or xsl:text element
            // should have the disable-escaping property set". The receiver
            // decides whether the property survives: only a final result tree's
            // pipeline keeps it (temporary output state ignores it).
            InstructionKind::Text {
                text,
                disable_output_escaping,
            } => out.text(text, *disable_output_escaping),

            InstructionKind::ValueOf { .. }
            | InstructionKind::Attribute { .. }
            | InstructionKind::Namespace { .. }
            | InstructionKind::Comment { .. }
            | InstructionKind::ProcessingInstruction { .. } => {
                self.simple_content_instruction(instruction, frame, cx, out)
            }

            InstructionKind::Sequence { select } => {
                let value = match select {
                    Some(id) => self.eval_expr(*id, frame, cx)?,
                    None => XPathValue::empty(),
                };
                for item in value.into_vec() {
                    out.append_item(&item)?;
                }
                Ok(())
            }

            InstructionKind::If { test, then } => {
                if self.ebv(*test, frame, cx)? {
                    self.eval_body(then, frame, cx, out)?;
                }
                Ok(())
            }

            InstructionKind::Choose { whens, otherwise } => {
                for (test, body) in whens {
                    if self.ebv(*test, frame, cx)? {
                        return self.eval_body(body, frame, cx, out);
                    }
                }
                match otherwise {
                    Some(body) => self.eval_body(body, frame, cx, out),
                    None => Ok(()),
                }
            }

            InstructionKind::ForEach { select, sort, body } => {
                let items = self.eval_expr(*select, frame, cx)?.into_vec();
                // §13.3: "the sequence of items selected by that instruction is
                // to be processed in sorted order"; the focus of the body is
                // then the position in the *sorted* sequence.
                let items = self.sort_sequence(items, sort, frame, cx)?;
                let size = items.len();
                for (index, item) in items.into_iter().enumerate() {
                    // §5.4: the focus is replaced and the frame is the same,
                    // but "when an xsl:for-each … instruction is evaluated …
                    // the current template rule becomes null for the
                    // evaluation of that instruction", so an xsl:next-match
                    // inside one is XTDE0560.
                    let mut inner = cx.with_focus(item, index + 1, size);
                    inner.current_rule = None;
                    self.eval_body(body, frame, &inner, out)?;
                }
                Ok(())
            }

            InstructionKind::ForEachGroup { .. } => {
                self.for_each_group(instruction, frame, cx, out)
            }

            InstructionKind::AnalyzeString { .. } => {
                self.analyze_string(instruction, frame, cx, out)
            }

            // §13.2: "The result of the xsl:perform-sort instruction is the
            // result of sorting its initial sequence using its contained sort
            // key specification."
            InstructionKind::PerformSort { select, sort, body } => {
                let items = match select {
                    Some(id) => self.eval_expr(*id, frame, cx)?.into_vec(),
                    None => {
                        let mut collector = self.collector();
                        self.eval_body(body, frame, cx, &mut collector)?;
                        collector.into_items()
                    }
                };
                for item in self.sort_sequence(items, sort, frame, cx)? {
                    out.append_item(&item)?;
                }
                Ok(())
            }

            InstructionKind::Variable {
                slot,
                value,
                as_type,
                ..
            } => {
                let value = self.var_value(value, as_type.as_ref(), frame, cx, codes::XTTE0570)?;
                frame.set(*slot, value);
                Ok(())
            }

            InstructionKind::ApplyTemplates {
                select,
                mode,
                params,
                sort,
            } => {
                let items = match select {
                    Some(id) => self.eval_expr(*id, frame, cx)?.into_vec(),
                    None => self.children_of_focus(cx)?,
                };
                let items = self.sort_sequence(items, sort, frame, cx)?;
                let mode = match mode {
                    ModeRef::Default => ModeKey::Default,
                    ModeRef::Current => cx.mode.clone(),
                    ModeRef::Named(name) => ModeKey::Named(name.clone()),
                };
                let params = self.eval_with_params(params, frame, cx)?;
                self.apply_to_items(items, mode, params, cx, out)
            }

            InstructionKind::CallTemplate { name, params } => {
                let id = self.sheet.named_template(name).ok_or_else(|| {
                    XsltError::new(
                        codes::XTSE0650,
                        format!("there is no template named {name}"),
                    )
                })?;
                // §10.1.1 / §9.10 row 9: a parameter the callee does not
                // declare is a static error, unless backwards-compatible
                // behaviour is enabled for the xsl:call-template instruction.
                // The compiler makes the same test over the whole stylesheet
                // (`compile::checks::check_call_template_params`), so this is a
                // belt-and-braces check on the path an embedder could otherwise
                // reach with a hand-built call; a **tunnel** `xsl:param` of the
                // callee does not satisfy a non-tunnel `xsl:with-param` (§10.1.2
                // keeps the two sets of parameters apart).
                if !self.sheet.is_backwards(instruction.ctx) {
                    let rule = self.sheet.template(id);
                    for param in params {
                        if !param.tunnel
                            && !rule
                                .params
                                .iter()
                                .any(|p| !p.tunnel && p.name == param.name)
                        {
                            return Err(XsltError::new(
                                codes::XTSE0680,
                                format!(
                                    "the template {name} has no parameter named {}",
                                    param.name
                                ),
                            ));
                        }
                    }
                }
                let params = self.eval_with_params(params, frame, cx)?;
                self.call_template(id, params, cx, out)
            }

            InstructionKind::LiteralElement {
                name,
                namespaces,
                attrs,
                attr_sets,
                inherit_namespaces,
                validation,
                body,
            } => {
                let boundary = self.element_boundary(validation, "a literal result element")?;
                out.validation_boundary(boundary)?;
                out.start_element(name, None, false)?;
                // §11.1: "The base URI of the new element is copied from the base URI of the
                // literal result element in the stylesheet" — kept where the element ends up
                // parentless (`Receiver::element_base_uri`); in content the parent decides.
                out.element_base_uri(&self.sheet.static_contexts.get(instruction.ctx).base_uri)?;
                if !*inherit_namespaces {
                    out.no_inherit_namespaces()?;
                }
                for (prefix, uri) in namespaces {
                    out.namespace(prefix, uri)?;
                }
                self.attribute_sets(attr_sets, frame, cx, out)?;
                for (attr_name, avt) in attrs {
                    let value = self.avt_text(avt, frame, cx)?;
                    out.attribute(
                        attr_name,
                        &constructed_attribute_value(attr_name, value),
                        None,
                    )?;
                }
                out.end_start_tag()?;
                self.eval_body(body, frame, cx, out)?;
                out.end_element()
            }

            InstructionKind::Element {
                name,
                namespace,
                attr_sets,
                inherit_namespaces,
                validation,
                body,
            } => {
                let boundary = self.element_boundary(validation, "xsl:element")?;
                let lexical = self.avt(name, frame, cx)?;
                let (prefix, local) =
                    lexical_qname(whitespace::trim(&lexical)).ok_or_else(|| {
                        XsltError::new(
                            codes::XTDE0820,
                            format!("{lexical:?} is not a lexical QName"),
                        )
                    })?;
                let uri = match namespace {
                    Some(avt) => {
                        let uri = self.avt(avt, frame, cx)?;
                        check_namespace_uri(&uri, codes::XTDE0835, self.xsd11())?;
                        uri
                    }
                    None => self.static_prefix(instruction, prefix).ok_or_else(|| {
                        XsltError::new(
                            codes::XTDE0830,
                            format!("the prefix {prefix:?} of {lexical:?} is not in scope"),
                        )
                    })?,
                };
                let prefix = if uri.is_empty() { "" } else { prefix };
                out.validation_boundary(boundary)?;
                out.start_element(&Name::qualified(prefix, local, &uri), None, false)?;
                // §11.2: "The base URI of the new element is copied from the base URI of the
                // xsl:element instruction in the stylesheet" (parentless only, as above).
                out.element_base_uri(&self.sheet.static_contexts.get(instruction.ctx).base_uri)?;
                if !*inherit_namespaces {
                    out.no_inherit_namespaces()?;
                }
                self.attribute_sets(attr_sets, frame, cx, out)?;
                out.end_start_tag()?;
                self.eval_body(body, frame, cx, out)?;
                out.end_element()
            }

            InstructionKind::Document { validation, body } => {
                // §11.5: a new document node whose content is the sequence
                // constructor; in element content it contributes its children.
                // "The temporary tree rooted at this document node forms the
                // result tree", so the content is written in temporary output
                // state (§19.1) and `disable-output-escaping` is ignored in it
                // (§20.2), wherever the children end up — and an
                // xsl:result-document in it is XTDE1480. "The optional
                // attributes type and validation may be used on the
                // xsl:document instruction to validate the contents of the new
                // document" (§19.2.2): `strip` untypes the tree, `preserve`
                // keeps what it contains, `strict`, `lax` and `type` validate
                // the document.
                let boundary = self.document_boundary(validation, "xsl:document")?;
                out.validation_boundary(boundary)?;
                out.start_document()?;
                out.document_base_uri(&self.sheet.static_contexts.get(instruction.ctx).base_uri)?;
                self.eval_body(
                    body,
                    frame,
                    &cx.temporary_output(),
                    &mut TemporaryOutputState::new(out),
                )?;
                out.end_document()
            }

            InstructionKind::Copy {
                copy_namespaces,
                inherit_namespaces,
                attr_sets,
                validation,
                body,
            } => self.copy_shallow(
                ShallowCopyNamespaces {
                    copy: copy_scope(*copy_namespaces),
                    inherit: *inherit_namespaces,
                },
                validation,
                attr_sets,
                body,
                &self.sheet.static_contexts.get(instruction.ctx).base_uri,
                frame,
                cx,
                out,
            ),

            InstructionKind::CopyOf {
                select,
                copy_namespaces,
                validation,
            } => {
                let value = self.eval_expr(*select, frame, cx)?;
                let scope = copy_scope(*copy_namespaces);
                // "These attributes are ignored when copying an item that is not an element,
                // attribute or document node" (§11.9.2): the validation is resolved for the first
                // node it applies to.
                let written = validation;
                let mut resolved = None;
                let mut validation_of = |this: &Self| -> Result<CopyValidation, XsltError> {
                    if let Some(validation) = resolved {
                        return Ok(validation);
                    }
                    let validation = this.copy_validation(written, "xsl:copy-of")?;
                    resolved = Some(validation);
                    Ok(validation)
                };
                for item in value.into_vec() {
                    // §11.9.2: every node of the selected sequence is
                    // *constructed anew*, so this is `append_copy`, never
                    // `append_item` — the difference only shows in a sequence
                    // collector, where `append_item` would keep the original.
                    // "These attributes are applied individually to each
                    // element, attribute, and document node that is selected".
                    match &item {
                        XmlItem::Node(nav) if nav.node_type() == DomNodeType::Attribute => {
                            let validation = validation_of(self)?;
                            self.copy_attribute_node(nav, scope, validation, out)?;
                        }
                        XmlItem::Node(nav)
                            if matches!(
                                nav.node_type(),
                                DomNodeType::Element | DomNodeType::Root
                            ) =>
                        {
                            let validation = validation_of(self)?;
                            if validation == CopyValidation::Preserve {
                                self.check_same_schema_set(nav)?;
                                if scope == CopyNamespaces::FixupOnly {
                                    self.check_namespace_sensitive_copy(nav, true)?;
                                }
                            }
                            out.append_copy(&item, scope, validation)?;
                        }
                        _ => out.append_copy(&item, scope, CopyValidation::Strip)?,
                    }
                }
                Ok(())
            }

            InstructionKind::Message {
                select,
                body,
                terminate,
            } => {
                let terminate = self.avt(terminate, frame, cx)?;
                // §2.2: an attribute value template's *effective* value that
                // is not a permitted value is the dynamic XTDE0030, not the
                // static XTSE0020 of a fixed attribute.
                let terminate = crate::names::parse_yes_no(&terminate, "terminate")
                    .map_err(|e| XsltError::new(codes::XTDE0030, e.message))?;
                let content = self.message_content(*select, body, frame, cx)?;
                let message = Message { content, terminate };
                if let Some(sink) = &self.message_sink {
                    sink(&message);
                }
                self.messages.borrow_mut().push(message);
                if terminate {
                    *self.terminated.borrow_mut() = true;
                    return Err(XsltError::new(
                        codes::XTMM9000,
                        "the transformation was terminated by xsl:message terminate=\"yes\"",
                    ));
                }
                Ok(())
            }

            InstructionKind::ResultDocument(rd) => self.result_document(instruction, rd, frame, cx),

            InstructionKind::Number(number) => self.number(number, frame, cx, out),

            // §18.2.3: an xsl:fallback that is reached normally does nothing.
            InstructionKind::Fallback => Ok(()),

            InstructionKind::ApplyImports { params } => {
                let params = self.eval_with_params(params, frame, cx)?;
                self.override_rule(true, params, cx, out)
            }

            InstructionKind::NextMatch { params } => {
                let params = self.eval_with_params(params, frame, cx)?;
                self.override_rule(false, params, cx, out)
            }

            // §18.2.3: no extension instruction is available here, so
            // evaluating one performs fallback — "the content of each of the
            // xsl:fallback children must be evaluated; it is a non-recoverable
            // dynamic error if it has no xsl:fallback children."
            InstructionKind::ExtensionInstruction {
                name,
                lexical,
                fallback,
            } => match fallback {
                Some(body) => self.eval_body(body, frame, cx, out),
                None => Err(XsltError::new(
                    codes::XTDE1450,
                    format!(
                        "no implementation of the extension instruction {lexical} \
                         (Q{{{}}}{}) is available, and it has no xsl:fallback child",
                        name.uri, name.local
                    ),
                )),
            },
        }
    }

    /// §11.9.1 `xsl:copy`, with its `validation` (§19.2.1.1, §19.2.2; `lax` and `type` were
    /// fenced by the caller).
    #[allow(clippy::too_many_arguments)]
    fn copy_shallow(
        &self,
        namespaces: ShallowCopyNamespaces,
        validation: &Validation,
        attr_sets: &[QName],
        body: &Body,
        instruction_base: &str,
        frame: &mut Frame<'t>,
        cx: &XsltContext<'t>,
        out: &mut dyn Receiver<'t>,
    ) -> Result<(), XsltError> {
        let Some(item) = cx.item.clone() else {
            return Err(XsltError::new(
                "XPDY0002",
                "xsl:copy has no context item to copy",
            ));
        };
        let nav = match item {
            // "When the context item is an atomic value, the xsl:copy
            // instruction returns this value."
            XmlItem::Atomic(value) => return out.append_item(&XmlItem::Atomic(value)),
            XmlItem::Node(nav) => nav,
        };
        match nav.node_type() {
            // A new document node (§19.2.2): `strict` validates it as a
            // document, `preserve` keeps what its content gives it, `strip`
            // untypes it.
            DomNodeType::Root => {
                out.validation_boundary(self.document_boundary(validation, "xsl:copy")?)?;
                out.start_document()?;
                self.eval_body(body, frame, cx, out)?;
                out.end_document()
            }
            // A new element (§19.2.1.1): with `preserve` "the copied element
            // will have a type annotation of xs:anyType … but any contained
            // nodes will have their type annotations retained in the same way
            // as with xsl:element"; `strict` validates it; `strip` untypes it.
            DomNodeType::Element => {
                let boundary = self.element_boundary(validation, "xsl:copy")?;
                if boundary == Boundary::Preserve && namespaces.copy == CopyNamespaces::FixupOnly {
                    self.check_namespace_sensitive_copy(&nav, false)?;
                }
                out.validation_boundary(boundary)?;
                out.start_element_like(&nav)?;
                // §11.9.1: "The base URI of a node is copied, except in the
                // case of an element node having an xml:base attribute, in
                // which case the base URI of the new node is taken as the value
                // of the xml:base attribute, resolved if it is relative against
                // the base URI of the xsl:copy instruction." It matters only
                // for a copy that stays parentless: one attached to a parent
                // "inherits its base URI from its parent node".
                if out.needs_element_base_uri() {
                    let base = match attr_ns(&nav, XML_NS, "base") {
                        Some(xml_base) => crate::resolver::resolve_uri(instruction_base, &xml_base),
                        None => crate::stylesheet::node_base_uri(&nav, instruction_base),
                    };
                    out.element_base_uri(&base)?;
                }
                if !namespaces.inherit {
                    out.no_inherit_namespaces()?;
                }
                if namespaces.copy == CopyNamespaces::All {
                    // §11.9.2: "all the namespace nodes of the original element
                    // are copied". A namespace *node* never has a zero-length
                    // URI, so an `xmlns=""` on the source element contributes
                    // none — and because the element `xsl:copy` produces is a
                    // **newly constructed** element, §5.7.1's last rule lets it
                    // inherit the default namespace of the element it is being
                    // constructed in (`namespace-3002`, spec bug 5857).
                    for (prefix, uri) in namespace_nodes_of(&nav, NamespaceAxisScope::ExcludeXml) {
                        out.namespace(&prefix, &uri)?;
                    }
                }
                self.attribute_sets(attr_sets, frame, cx, out)?;
                out.end_start_tag()?;
                self.eval_body(body, frame, cx, out)?;
                out.end_element()
            }
            // "the xsl:copy instruction returns a new node that is a copy of
            // the context node … The sequence constructor, if present, is not
            // evaluated." A *new* node: `append_copy`, so that a copy landing
            // in a sequence is parentless rather than the original node. An
            // attribute is validated as its validation says (§19.2.1.1:
            // "Where the node being copied is an attribute, the copied
            // attribute will retain its type annotation" under `preserve`).
            DomNodeType::Attribute => {
                let validation = self.copy_validation(validation, "xsl:copy")?;
                self.copy_attribute_node(&nav, namespaces.copy, validation, out)
            }
            _ => out.append_copy(&XmlItem::Node(nav), namespaces.copy, CopyValidation::Strip),
        }
    }

    fn attribute_sets(
        &self,
        names: &[QName],
        frame: &mut Frame<'t>,
        cx: &XsltContext<'t>,
        out: &mut dyn Receiver<'t>,
    ) -> Result<(), XsltError> {
        let mut seen: Vec<QName> = Vec::new();
        self.attribute_sets_inner(names, &mut seen, frame, cx, out)
    }

    fn attribute_sets_inner(
        &self,
        names: &[QName],
        seen: &mut Vec<QName>,
        frame: &mut Frame<'t>,
        cx: &XsltContext<'t>,
        out: &mut dyn Receiver<'t>,
    ) -> Result<(), XsltError> {
        for name in names {
            if seen.contains(name) {
                return Err(XsltError::new(
                    codes::XTSE0720,
                    format!("the attribute set {name} uses itself"),
                ));
            }
            let Some(set) = self.sheet.attribute_set(name) else {
                return Err(XsltError::new(
                    codes::XTSE0710,
                    format!("there is no attribute set named {name}"),
                ));
            };
            // A set that uses another recurses here with no template
            // invocation to check the stack, so only the stack guard stops a
            // long enough chain of them from overflowing it.
            self.check_stack()?;
            seen.push(name.clone());
            // §10.2: each declaration in turn, its own use-attribute-sets
            // before its own attributes.
            for decl in &set.declarations {
                self.attribute_sets_inner(&decl.use_attribute_sets, seen, frame, cx, out)?;
                for attribute in &decl.attributes {
                    self.eval(attribute, frame, cx, out)?;
                }
            }
            seen.pop();
        }
        Ok(())
    }

    // ── Helpers the instruction bodies above need ────────────────────────

    fn children_of_focus(&self, cx: &XsltContext<'t>) -> Result<Vec<XmlItem<Nav<'t>>>, XsltError> {
        match &cx.item {
            Some(XmlItem::Node(nav)) => Ok(children_of(nav)),
            // > \[ERR XTTE0510\] It is a type error if an xsl:apply-templates
            // > instruction with no select attribute is evaluated when the
            // > context item is not a node.
            Some(XmlItem::Atomic(_)) => Err(XsltError::new(
                codes::XTTE0510,
                "xsl:apply-templates with no select needs a node as the context item",
            )),
            None => Err(XsltError::new(
                "XPDY0002",
                "xsl:apply-templates has no context item",
            )),
        }
    }

    /// The namespace a prefix is bound to in an instruction's static context.
    fn static_prefix(&self, instruction: &Instruction, prefix: &str) -> Option<String> {
        let sc = self.sheet.static_contexts.get(instruction.ctx);
        if prefix.is_empty() {
            return Some(sc.resolve_prefix("").unwrap_or_default());
        }
        sc.resolve_prefix(prefix)
    }
}

/// The namespace URI a node-construction instruction was handed, checked
/// against §11.2 / §11.3 / §11.7.
///
/// > \[ERR XTDE0835\] It is a non-recoverable dynamic error if the effective
/// > value of the `namespace` attribute is not in the lexical space of the
/// > `xs:anyURI` data type or if it is the string
/// > `http://www.w3.org/2000/xmlns/`.
///
/// XTDE0865 (`xsl:attribute`) and XTDE0905 (`xsl:namespace`, on the node's
/// string value) are the same sentence, so the check is shared and the caller
/// passes its code.
///
/// The XMLNS namespace is named outright. The `xs:anyURI` half is two rules, and
/// nothing more, because nothing more is derivable:
///
/// 1. **Every character must match XML's `Char` production.** XML Schema 1.1
///    Part 2 §3.3.17.2: "The ·lexical space· of `anyURI` is the set of finite-length
///    sequences of zero or more characters (as defined in \[XML\]) that ·match·
///    the `Char` production from \[XML\]." That is the *whole* constraint the
///    datatype imposes; the same section says so outright: "Because it is
///    impractical for processors to check that a value is a context-appropriate
///    URI reference, neither the syntactic constraints defined by the definitions
///    of individual schemes nor the generic syntactic constraints defined by
///    \[RFC 3987\] and \[RFC 3986\] and their successors are part of this
///    datatype as defined here."
///
///    So tab, newline, carriage return and U+0085 — all of them XML `Char`s —
///    are **in** the lexical space, as are `"` (`namespace-3005` builds such a
///    URI and expects it to work) and every other printable character. Only the
///    C0 controls XML itself forbids, the surrogates and the two non-characters
///    `#xFFFE`/`#xFFFF` are out; a `char::is_control` test rejected far more
///    than that.
///
/// 2. **At most one `#`.** This is *not* derivable from XML Schema 1.1
///    Part 2. It comes from XSD **1.0** Part 2
///    §3.2.17.1, where `anyURI`'s lexical space is the "finite-length character
///    sequences which, when the algorithm defined in Section 5.4 of \[XML
///    Linking Language\] is applied to them, result in strings which are legal
///    URIs according to \[RFC 2396\], as amended by \[RFC 2732\]" — a grammar
///    with at most one fragment separator. The W3C XSLT test suite selects that
///    reading explicitly:
///    `error-0905a` feeds `####` to `xsl:namespace` and requires XTDE0905, under
///    the dependency `<feature value="XSD_1.1" satisfied="false"/>`, while its
///    twin `error-0905b` runs the same stylesheet for an XSD 1.1 processor and
///    requires **no** error, citing W3C bug 30180. So the rule holds where
///    `xs:anyURI` is XML Schema 1.0's — a basic processor and a schema-aware one
///    with an XML Schema 1.0 context (`error-0905a`) — and not in an XML Schema
///    1.1 context (`xsd11`, `SchemaContextBuilder::xsd_version`),
///    whose `xs:anyURI` is XML Schema 1.1 Part 2's: rule 1 alone
///    (`error-0905b`). (`xsd-schema`'s own `xs:anyURI` validation accepts `####`
///    in both versions.)
///
/// Nothing else. `error-0835a` (`##not-a-uri`) and `error-0865a`
/// (`http://####/`) were relaxed in 2019 — "Processors have dispensation to
/// treat all strings as valid namespaces" — and now accept either the error or
/// success, so they constrain nothing either way.
fn check_namespace_uri(uri: &str, code: &str, xsd11: bool) -> Result<(), XsltError> {
    /// The namespace `xmlns` declarations themselves nominally live in; no
    /// node may be in it (§5.7.3's XDM constraints, erratum E6).
    const XMLNS_NS: &str = "http://www.w3.org/2000/xmlns/";
    if uri == XMLNS_NS {
        return Err(XsltError::new(
            code,
            format!("{XMLNS_NS} cannot be used as a namespace URI"),
        ));
    }
    if !uri.chars().all(is_xml_char) || (!xsd11 && uri.matches('#').count() > 1) {
        return Err(XsltError::new(
            code,
            format!("{uri:?} is not in the lexical space of xs:anyURI"),
        ));
    }
    Ok(())
}

/// XML 1.0 `Char`: `#x9 | #xA | #xD | [#x20-#xD7FF] | [#xE000-#xFFFD] |
/// [#x10000-#x10FFFF]`.
///
/// Rust's `char` cannot hold a surrogate, so the two printable ranges reduce to
/// "at least `#x20`, and not `#xFFFE`/`#xFFFF`".
fn is_xml_char(c: char) -> bool {
    matches!(c, '\t' | '\n' | '\r') || (c >= '\u{20}' && c != '\u{FFFE}' && c != '\u{FFFF}')
}

/// The two namespace settings of `xsl:copy` (§11.9.1): which of the source
/// element's namespace nodes the copy carries, and whether the copy's own
/// namespace nodes reach the content constructed inside it.
#[derive(Clone, Copy)]
struct ShallowCopyNamespaces {
    copy: CopyNamespaces,
    inherit: bool,
}

/// The `copy-namespaces` setting of a copying instruction (§11.9.1, §11.9.2).
fn copy_scope(copy_namespaces: bool) -> CopyNamespaces {
    if copy_namespaces {
        CopyNamespaces::All
    } else {
        CopyNamespaces::FixupOnly
    }
}

/// §11.8: "In the generated comment node, the processor must insert a space
/// after any occurrence of `-` that is followed by another `-` or that ends
/// the comment." A silent repair, not an error: `--` becomes `- -` and a
/// trailing `-` becomes `- `, so the node can always be serialized.
fn repair_comment(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        out.push(c);
        if c == '-' && matches!(chars.peek(), None | Some('-')) {
            out.push(' ');
        }
    }
    out
}

/// §11.6: "If the result of evaluating the content of the
/// `xsl:processing-instruction` contains the string `?>`, this string is
/// modified by inserting a space between the `?` and `>` characters."
fn repair_pi_data(data: &str) -> String {
    data.replace("?>", "? >")
}

/// The value a **constructed** attribute takes (§11.1.2 for a literal result
/// element's attributes, §11.3 for `xsl:attribute`):
///
/// > If the name of a constructed attribute is `xml:id`, the processor must
/// > perform attribute value normalization by effectively applying the
/// > `normalize-space` function to the value of the attribute, and the
/// > resulting attribute node must be given the is-id property.
///
/// The is-id property is the tree builder's business (it registers every
/// `xml:id`); the normalization is this crate's. A *copied* `xml:id` is left as
/// it is — §11.9.1 makes normalizing it implementation-defined.
fn constructed_attribute_value<'v>(name: &Name, value: Cow<'v, str>) -> Cow<'v, str> {
    if name.uri == XML_NS && name.local == "id" {
        whitespace::tokens(&value)
            .collect::<Vec<_>>()
            .join(" ")
            .into()
    } else {
        value
    }
}
