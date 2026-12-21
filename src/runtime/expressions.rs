//! The bridge to the XPath engine: evaluating a compiled expression with the
//! focus and the variable bindings of §5.4, and recovering an XSLT error code
//! from an `XPathError` on the way out.

use std::time::SystemTime;

use xsd_schema::types::TimezoneOffset;
use xsd_schema::xpath::functions::{effective_boolean_value, XPathValue};
use xsd_schema::xpath::{XPathError, XPathSession};

use super::context::XsltContext;
use super::functions::XsltEvaluator;
use super::{Frame, Transformation};
use crate::error::XsltError;
use crate::model::*;
use crate::receiver::Nav;

impl<'a, 't> Transformation<'a, 't> {
    // ── Expressions ──────────────────────────────────────────────────────

    pub(super) fn ebv(
        &self,
        id: ExprId,
        frame: &Frame<'t>,
        cx: &XsltContext<'t>,
    ) -> Result<bool, XsltError> {
        let value = self.eval_expr(id, frame, cx)?;
        effective_boolean_value(&value).map_err(|e| self.xpath_error(e))
    }

    pub(super) fn eval_expr(
        &self,
        id: ExprId,
        frame: &Frame<'t>,
        cx: &XsltContext<'t>,
    ) -> Result<XPathValue<Nav<'t>>, XsltError> {
        let compiled = self.sheet.expr(id);
        // §5.3: a static error that forwards-compatible behaviour deferred
        // fails the expression now that it is evaluated.
        if let Some(deferred) = &compiled.deferred {
            return Err(deferred.clone());
        }
        let ctx = self.sheet.context(compiled.ctx);

        // Bind only the slots the expression references (§7.5), as the
        // compiler listed them. A global variable is evaluated first, on first
        // use (§9.5): that can fail, and it evaluates an expression of its own.
        let mut globals = Vec::new();
        for &(slot, index) in compiled.globals.iter() {
            globals.push((slot, self.global(index)?));
        }

        let evaluator = XsltEvaluator {
            run: self,
            cx,
            sc: self.sheet.static_contexts.get(compiled.ctx),
        };
        let item = cx.item.clone();
        let (position, size) = (cx.position, cx.size);
        let result = self.with_session(|session| {
            compiled
                .expr
                .evaluator(ctx)
                .run_in_session_with::<Nav<'t>, _>(session, None, |ev| {
                    // A local the frame does not hold yet reads as the empty
                    // sequence.
                    for &(slot, index) in compiled.locals.iter() {
                        let value = frame.get(index).cloned().unwrap_or_else(XPathValue::empty);
                        ev.set_variable(slot, value);
                    }
                    for (slot, value) in globals {
                        ev.set_variable(slot, value);
                    }
                    let dynamic = ev.context();
                    dynamic.context_item = item;
                    dynamic.context_position = position;
                    dynamic.context_size = size;
                    // An expression that calls only the engine's own
                    // functions is evaluated with the engine's evaluator,
                    // which is what `XsltEvaluator` hands those calls to.
                    if !compiled.builtin_calls_only {
                        dynamic.set_function_evaluator(Some(&evaluator));
                    }
                    // Compiled regular expressions outlive this evaluation.
                    dynamic.set_regex_cache(Some(&self.xpath_regexes));
                })
        });
        result.map_err(|e| self.xpath_error(e))
    }

    /// Runs `f` with an idle XPath session of the run, and puts the session
    /// back when `f` returns, whether its evaluation succeeded or failed (the
    /// engine leaves a session usable after an error).
    ///
    /// A session serves one evaluation at a time, and an evaluation can start
    /// another before it ends — a stylesheet function, a key's `use`
    /// expression, a pattern predicate, a global variable on first use — so
    /// the run keeps a stack of idle sessions (`xpath_sessions`): this takes
    /// the top one, or makes one when every session is in use further out.
    /// The borrow of the stack ends before `f` runs, because `f` may come back
    /// here. A session goes back only while fewer than
    /// [`IDLE_SESSIONS`](super::IDLE_SESSIONS) are idle: a deep recursion makes
    /// one per level, and the run keeps no more than that after it unwinds.
    pub(super) fn with_session<R>(&self, f: impl FnOnce(&mut XPathSession<Nav<'t>>) -> R) -> R {
        let idle = self.xpath_sessions.borrow_mut().pop();
        let mut session = idle.unwrap_or_else(|| Box::new(self.new_session()));
        let result = f(&mut session);
        let mut sessions = self.xpath_sessions.borrow_mut();
        if sessions.len() < super::IDLE_SESSIONS {
            sessions.push(session);
        }
        result
    }

    /// A new XPath session for this run: every evaluation in it reports the
    /// run's instant ([`instant`](Self::instant)) as its current dateTime, in
    /// the run's implicit timezone ([`implicit_timezone`](Self::implicit_timezone)),
    /// which is also the implicit timezone it starts with.
    ///
    /// §5.4.3.2: "The current date and time represents an
    /// implementation-dependent point in time during processing of the
    /// transformation; it does not change during the course of the
    /// transformation. The implicit timezone is implementation-defined." §5.4.3
    /// adds that "function implementations, current dateTime, implicit
    /// timezone, … must be stable" for the duration of the transformation. The
    /// engine keeps a session's instant from one evaluation to the next, and
    /// expresses it in each evaluation's implicit timezone; so every session of
    /// the run is given the same instant and the same timezone, and
    /// `current-dateTime()`, `current-date()`, `current-time()` and
    /// `implicit-timezone()` give one value each in every expression of the
    /// run, however deeply nested.
    fn new_session(&self) -> XPathSession<Nav<'t>> {
        let mut session = XPathSession::new();
        if let Some(now) = self.instant() {
            session.set_current_time(now);
        }
        session.set_implicit_timezone(Some(self.implicit_timezone()));
        session
    }

    /// The instant of this transformation: the system clock, read once, when
    /// the run's first session is made ([`new_session`](Self::new_session)).
    /// `None` on a target whose standard library has no clock
    /// (`wasm*-unknown-unknown`, where `SystemTime::now` panics): there a
    /// session reads the engine's host clock, which is `None` too, and
    /// `current-dateTime()` is the engine's XPDY0002.
    fn instant(&self) -> Option<SystemTime> {
        *self.instant.get_or_init(|| {
            #[cfg(all(target_family = "wasm", target_os = "unknown"))]
            {
                None
            }
            #[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
            {
                Some(SystemTime::now())
            }
        })
    }

    /// The implicit timezone of this transformation:
    /// [`TransformOptions::implicit_timezone`](super::TransformOptions::implicit_timezone)
    /// when the host set it, else UTC. Every expression of the run starts with
    /// it ([`new_session`](Self::new_session)), and the comparisons the
    /// processor makes itself use it for a date or time without a timezone
    /// (sort keys, key values, grouping keys), so that they agree with the
    /// expressions' `lt` and `eq`.
    pub(super) fn implicit_timezone(&self) -> TimezoneOffset {
        self.options
            .implicit_timezone
            .unwrap_or(TimezoneOffset::UTC)
    }

    /// Turns an `XPathError` back into an `XsltError`: the error the evaluator
    /// raised inside a function call travels as the engine error's host
    /// payload and comes back unchanged.
    ///
    /// The `None` arm assigns [`codes_internal::INTERNAL`], and since
    /// [`XsltError::is_recoverable_in_pattern`] refuses to recover from that
    /// code, the arm has to mean what it says. Two of the engine's uncoded
    /// variants are not internal failures at all but ordinary type errors of
    /// the stylesheet, and XPath 2.0 §B.2 gives them a code:
    ///
    /// > If the operator is not defined for the types of its operands, a type
    /// > error is raised \[err:XPTY0004\].
    ///
    /// They are mapped to it here, so that everything left in the `None` arm is
    /// genuinely a broken invariant of the engine or of this crate.
    ///
    /// [`codes_internal::INTERNAL`]: crate::error::codes_internal::INTERNAL
    pub(super) fn xpath_error(&self, e: XPathError) -> XsltError {
        // An error the processor raised inside a function call is its host
        // payload; an error the engine identifies by an error QName (what
        // `fn:error` raises) is reported by that QName's local name.
        if let Some(raised) = crate::error::raised_error_to_xslt(&e) {
            return raised;
        }
        match e.error_code() {
            Some(code) => XsltError::new(code, e.to_string()),
            None => match e {
                XPathError::BinaryOperatorNotDefined { .. }
                | XPathError::UnaryOperatorNotDefined { .. } => {
                    XsltError::new("XPTY0004", e.to_string())
                }
                _ => XsltError::internal(e.to_string()),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::Arena;
    use xsd_schema::namespace::NameTable;

    use crate::{Compiler, TransformOptions, XsltFunctions};

    /// Runs a stylesheet whose declarations are `declarations` and whose
    /// template for `/` has `body`, over `<doc/>`, and returns whether the run
    /// succeeded and how many idle XPath sessions it kept.
    fn sessions_after(declarations: &str, body: &str) -> (bool, usize) {
        let main = format!(
            r#"<xsl:stylesheet version="2.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform"
                 xmlns:f="urn:f" exclude-result-prefixes="f">
                 {declarations}
                 <xsl:template match="/"><out>{body}</out></xsl:template>
               </xsl:stylesheet>"#
        );
        let functions = XsltFunctions::new();
        let names = NameTable::new();
        let sheet = Compiler::new(&names, &functions)
            .compile_str(&main, "file:///sessions/main.xsl")
            .expect("the stylesheet compiles");
        let arena = Arena::new();
        let run = sheet.transformation(&arena, TransformOptions::default());
        let ok = run
            .transform_source("file:///sessions/in.xml", "<doc/>")
            .is_ok();
        let kept = run.xpath_sessions.borrow().len();
        (ok, kept)
    }

    const NESTED: &str = r#"
        <xsl:function name="f:b"><xsl:param name="n"/><xsl:sequence select="$n + 1"/></xsl:function>
        <xsl:function name="f:a"><xsl:param name="n"/><xsl:sequence select="f:b($n) * 2"/></xsl:function>"#;

    /// An evaluation that starts while others are running takes a session of
    /// its own, and every session goes back when its evaluation ends: after
    /// evaluations nested three deep (the template's expression, the body of
    /// `f:a`, the body of `f:b`) the run keeps three idle sessions, however
    /// many evaluations it made.
    #[test]
    fn the_run_keeps_one_session_per_level_of_nesting() {
        assert_eq!(
            sessions_after(NESTED, r#"<xsl:value-of select="f:a(1), f:a(2)"/>"#),
            (true, 3)
        );
        assert_eq!(
            sessions_after(
                NESTED,
                r#"<xsl:value-of select="1"/><xsl:value-of select="2"/>"#
            ),
            (true, 1)
        );
    }

    /// An evaluation that ends in an error gives its session back like one
    /// that succeeds, at every level the error passes through: the run fails,
    /// and its three sessions are idle.
    #[test]
    fn an_evaluation_that_fails_gives_its_session_back() {
        let failing = r#"
            <xsl:function name="f:b"><xsl:param name="n"/><xsl:sequence select="$n idiv 0"/></xsl:function>
            <xsl:function name="f:a"><xsl:param name="n"/><xsl:sequence select="f:b($n) * 2"/></xsl:function>"#;
        assert_eq!(
            sessions_after(failing, r#"<xsl:value-of select="f:a(1)"/>"#),
            (false, 3)
        );
    }

    /// A recursion deeper than [`IDLE_SESSIONS`](super::super::IDLE_SESSIONS)
    /// levels makes a session per level, and the run keeps no more than that
    /// many once it unwinds. (On a large stack: a debug build's frames would
    /// reach the stack guard of a test thread first.)
    #[test]
    fn a_deep_recursion_leaves_a_bounded_number_of_sessions() {
        let kept = crate::run_on_large_stack(crate::DEFAULT_STACK_SIZE, || {
            let recursion = r#"
                <xsl:function name="f:down"><xsl:param name="n"/>
                  <xsl:sequence select="if ($n = 0) then 0 else f:down($n - 1) + 1"/>
                </xsl:function>"#;
            sessions_after(recursion, r#"<xsl:value-of select="f:down(200)"/>"#)
        });
        assert_eq!(kept, (true, super::super::IDLE_SESSIONS));
    }
}
