//! The XSLT half of the dynamic context (§5.4) and the variable frame
//! the compiler numbered slots in.

use std::collections::HashMap;
use std::rc::Rc;

use xsd_schema::types::XmlValue;
use xsd_schema::xpath::functions::XPathValue;
use xsd_schema::xpath::XmlItem;

use crate::model::{ModeKey, RuleId};
use crate::names::QName;
use crate::receiver::Nav;

/// A variable frame: slot-indexed, as the compiler numbered them.
#[derive(Default)]
pub struct Frame<'t> {
    slots: Vec<Option<XPathValue<Nav<'t>>>>,
}

impl<'t> Frame<'t> {
    pub fn with_slots(n: usize) -> Self {
        Self {
            slots: (0..n).map(|_| None).collect(),
        }
    }

    pub fn set(&mut self, slot: usize, value: XPathValue<Nav<'t>>) {
        if self.slots.len() <= slot {
            self.slots.resize_with(slot + 1, || None);
        }
        self.slots[slot] = Some(value);
    }

    pub fn get(&self, slot: usize) -> Option<&XPathValue<Nav<'t>>> {
        self.slots.get(slot).and_then(Option::as_ref)
    }
}

/// Tunnel parameters (§10.1.2): a persistent map that travels through every
/// call until something overrides it.
type TunnelMap<'t> = HashMap<QName, XPathValue<Nav<'t>>>;

/// The current group and the current grouping key while an
/// `xsl:for-each-group` body or sort key is evaluated (§14.1, §14.2).
pub(crate) struct CurrentGroup<'t> {
    /// "the collection of related items that are processed collectively in one
    /// iteration of the xsl:for-each-group element", in population order.
    pub(crate) items: Vec<XmlItem<Nav<'t>>>,
    /// "the grouping key of the initial item in the group, after atomization
    /// and casting of xs:untypedAtomic to xs:string"; `None` for
    /// `group-starting-with` / `group-ending-with`, where "the current grouping
    /// key is the empty sequence".
    pub(crate) key: Option<XmlValue>,
    /// A number no other group of the run has (the first is 1): the key
    /// indexes built for this group are kept under it (`runtime/keys.rs`), and
    /// dropped when the group's evaluation ends. Never an address, which a
    /// later group could reuse.
    pub(crate) serial: u64,
}

/// The current captured substrings while an `xsl:matching-substring` is
/// evaluated (§15.2).
///
/// > \[Definition: While the xsl:matching-substring instruction is active, a
/// > set of current captured substrings is available, corresponding to the
/// > parenthesized sub-expressions of the regular expression.\]
pub(crate) struct CapturedSubstrings {
    /// Indexed by group number: 0 is the whole match ("The zeroeth captured
    /// substring is the string that matches the entire regex"), N the
    /// subexpression "contained by the Nth left parenthesis in the regex".
    /// `None` for a group that did not take part in the match; the vector
    /// ends at the highest-numbered group that did, so a missing entry is a
    /// group that does not exist or did not take part — both are "" to
    /// `regex-group()`.
    pub(crate) groups: Vec<Option<String>>,
    /// A number no other activation of the run has — shared with the current
    /// group's (`CurrentGroup::serial`), so that whichever of the two was
    /// created later has the larger number: the key indexes built while this
    /// activation is current are kept under it (`runtime/keys.rs`), and
    /// dropped when its `xsl:matching-substring` ends.
    pub(crate) serial: u64,
}

impl CapturedSubstrings {
    /// `regex-group($n)` (§15.2): "The function returns the zero-length
    /// string if there is no captured substring with the relevant number" —
    /// a negative number, a group the regular expression does not have, one
    /// that "did not match any part of the input string", or one that
    /// "matched a zero-length substring".
    pub(crate) fn group(&self, n: i64) -> &str {
        usize::try_from(n)
            .ok()
            .and_then(|n| self.groups.get(n))
            .and_then(Option::as_deref)
            .unwrap_or("")
    }
}

/// The XSLT half of the dynamic context (§5.4).
#[derive(Clone)]
pub struct XsltContext<'t> {
    /// The focus: context item, position and size.
    pub item: Option<XmlItem<Nav<'t>>>,
    pub position: usize,
    pub size: usize,
    /// What `current()` returns — the focus of the innermost instruction, not
    /// of the expression being evaluated (§16.6.2).
    pub current: Option<XmlItem<Nav<'t>>>,
    pub mode: ModeKey,
    /// The current template rule (§5.4) — one *alternative* of a declaration's
    /// pattern, because that is what §6.4 calls a template rule.
    pub current_rule: Option<RuleId>,
    /// The tunnel parameters; `None` when there are none, so that a context
    /// with none — every one built from [`empty`](Self::empty) — allocates
    /// nothing for them.
    pub tunnel: Option<Rc<TunnelMap<'t>>>,
    /// The current group and grouping key (§14.1, §14.2); `None` when both are
    /// the empty sequence. §5.4.4: set by `xsl:for-each-group`, cleared by
    /// "calls on stylesheet functions" — and by nothing else, so a template
    /// invoked from a group's body still sees it, and so does a key
    /// specifier evaluated for a `key()` call made there
    /// (`Transformation::key_lookup`). A context built from
    /// [`empty`](Self::empty) has none: a stylesheet function's body, a global
    /// variable, a pattern (a key's `match` included).
    pub(crate) group: Option<Rc<CurrentGroup<'t>>>,
    /// The current captured substrings (§15.2); `None` when they are the
    /// empty sequence. Set by `xsl:matching-substring`, emptied by
    /// `xsl:non-matching-substring` — and, by being absent from a context
    /// built from [`empty`](Self::empty), during "a pattern or a stylesheet
    /// function" and a global variable's evaluation (§5.4.3's initial value).
    /// Everything else carries it through: "The value of the current
    /// captured substrings is unaffected through calls of
    /// xsl:apply-templates, xsl:call-template, xsl:apply-imports or
    /// xsl:next-match, or by expansion of named attribute sets." A key
    /// specifier evaluated for a `key()` call sees the call's
    /// (`Transformation::key_lookup`).
    pub(crate) captured: Option<Rc<CapturedSubstrings>>,
    /// Whether instructions are evaluated in final output state (§19.1):
    ///
    /// > The instructions in the initial template are evaluated in final
    /// > output state. An instruction is evaluated in the same output state as
    /// > its calling instruction, except that xsl:variable, xsl:param,
    /// > xsl:with-param, xsl:attribute, xsl:comment, xsl:processing-instruction,
    /// > xsl:namespace, xsl:value-of, xsl:function, xsl:key, xsl:sort, and
    /// > xsl:message always evaluate the instructions in their contained
    /// > sequence constructor in temporary output state.
    ///
    /// A context built from [`empty`](Self::empty) is in temporary output
    /// state — a stylesheet function's body, a key specifier, a global
    /// variable, a pattern — and only the run's initial context is set to
    /// final; everything else inherits the caller's state through the clones
    /// of this context, which is what makes the state follow
    /// `xsl:apply-templates` and `xsl:call-template` dynamically. The
    /// constructs §19.1 lists clear it for their sequence constructor
    /// ([`temporary_output`](Self::temporary_output)), and so does
    /// `xsl:document`, whose content is a temporary tree (§11.5: "The
    /// temporary tree rooted at this document node forms the result tree";
    /// temporary output state "applies when instructions are writing to a
    /// temporary tree or any other non-final destination").
    pub(crate) final_output: bool,
}

impl<'t> XsltContext<'t> {
    pub(super) fn empty() -> Self {
        Self {
            item: None,
            position: 0,
            size: 0,
            current: None,
            mode: ModeKey::Default,
            current_rule: None,
            tunnel: None,
            group: None,
            captured: None,
            final_output: false,
        }
    }

    /// This context in temporary output state (§19.1): itself when it already
    /// is, a copy otherwise — so the copy is only made in final output state.
    pub(super) fn temporary_output(&self) -> std::borrow::Cow<'_, Self> {
        if self.final_output {
            std::borrow::Cow::Owned(Self {
                final_output: false,
                ..self.clone()
            })
        } else {
            std::borrow::Cow::Borrowed(self)
        }
    }

    /// The transitions that replace the focus: `xsl:for-each`,
    /// `xsl:apply-templates` and the built-in rules all set `current()` to the
    /// new focus item.
    pub(super) fn with_focus(&self, item: XmlItem<Nav<'t>>, position: usize, size: usize) -> Self {
        let mut inner = self.for_selection(self.mode.clone(), self.current_rule, size);
        inner.set_focus(item, position);
        inner
    }

    /// The context in which the items of a selection of `size` items are
    /// processed one after another — by `xsl:for-each`, `xsl:apply-templates`
    /// and the built-in rules — in `mode` and with `current_rule`, before
    /// [`set_focus`](Self::set_focus) gives it the first item. What the items
    /// share (the mode, the tunnel parameters, the current group and captured
    /// substrings, the output state) is copied from this context once for the
    /// whole selection.
    pub(super) fn for_selection(
        &self,
        mode: ModeKey,
        current_rule: Option<RuleId>,
        size: usize,
    ) -> Self {
        Self {
            item: None,
            position: 0,
            size,
            current: None,
            mode,
            current_rule,
            tunnel: self.tunnel.clone(),
            group: self.group.clone(),
            captured: self.captured.clone(),
            final_output: self.final_output,
        }
    }

    /// Replaces the focus with `item` at `position` of the selection, and
    /// `current()` with it too (§16.6.2).
    pub(super) fn set_focus(&mut self, item: XmlItem<Nav<'t>>, position: usize) {
        self.item = Some(item.clone());
        self.current = Some(item);
        self.position = position;
    }
}
