//! A pipeline that sends whole start tags
//! (`ComplexContentNormalizer::sending_whole_start_tags`) builds the tree, and
//! raises the errors, of one that sends a start tag event by event: names,
//! prefixes, declarations and their order, attribute order, ids, the namespace
//! nodes in scope and the `disable-output-escaping` marks.

use bumpalo::Bump;
use pretty_assertions::assert_eq;
use xsd_schema::document::BufferDocument;
use xsd_schema::namespace::NameTable;
use xsd_schema::navigator::{DomNavigator, DomNodeType, NamespaceAxisScope};
use xsd_schema::types::value::XmlValue;
use xsd_schema::xpath::XmlItem;

use crate::error::{codes, XsltError};
use crate::receiver::{
    ComplexContentNormalizer, CopyNamespaces, CopyValidation, Name, Nav, Receiver, ResultBuilder,
};
use crate::serialize::EscapingMarks;

const XML: &str = "http://www.w3.org/XML/1998/namespace";

/// The namespace nodes on an axis of the element, in the axis's order.
fn namespaces(element: &Nav<'_>, scope: NamespaceAxisScope) -> String {
    let mut found = Vec::new();
    let mut ns = element.clone();
    if ns.move_to_first_namespace(scope) {
        loop {
            found.push(format!("{}={}", ns.local_name(), ns.value()));
            if !ns.move_to_next_namespace(scope) {
                break;
            }
        }
    }
    found.join(" ")
}

/// Everything the tree says about each node, one line per node.
fn dump(doc: &BufferDocument<'_>) -> Vec<String> {
    fn walk(nav: &Nav<'_>, depth: usize, out: &mut Vec<String>) {
        let name = |n: &Nav<'_>| format!("{}|{}|{}", n.prefix(), n.local_name(), n.namespace_uri());
        let pad = "  ".repeat(depth);
        match nav.node_type() {
            DomNodeType::Element => {
                let own = namespaces(nav, NamespaceAxisScope::Local);
                let all = namespaces(nav, NamespaceAxisScope::All);
                out.push(format!("{pad}<{}> own[{own}] all[{all}]", name(nav)));
                let mut attr = nav.clone();
                if attr.move_to_first_attribute() {
                    loop {
                        out.push(format!("{pad}  @{} = {:?}", name(&attr), attr.value()));
                        if !attr.move_to_next_attribute() {
                            break;
                        }
                    }
                }
            }
            kind => out.push(format!("{pad}{kind:?} {} {:?}", name(nav), nav.value())),
        }
        let mut child = nav.clone();
        if child.move_to_first_child() {
            loop {
                walk(&child, depth + 1, out);
                if !child.move_to_next_sibling() {
                    break;
                }
            }
        }
    }
    let mut out = Vec::new();
    walk(&doc.create_navigator(), 0, &mut out);
    for id in ["i1", "i2"] {
        out.push(format!("id {id}: {:?}", doc.get_element_by_id(id)));
    }
    out
}

/// What the script `play` builds: the tree and its marks, or the error.
type Built = Result<(Vec<String>, EscapingMarks), String>;

fn build<'t>(
    arena: &'t Bump,
    names: &'t NameTable,
    whole: bool,
    play: &dyn Fn(&mut dyn Receiver<'t>) -> Result<(), XsltError>,
) -> Built {
    let builder = ResultBuilder::new(arena, names, None).expect("builder");
    let mut out = ComplexContentNormalizer::new(builder).honouring_disabled_escaping();
    if whole {
        out = out.sending_whole_start_tags();
        assert!(out.whole_tags.is_some(), "an untyped builder takes them");
    }
    let played = out
        .start_document()
        .and_then(|()| play(&mut out))
        .and_then(|()| out.end_document());
    played.map_err(|e| format!("{} {e}", e.code))?;
    let (doc, marks) = out.into_inner().finish_with_marks().expect("finish");
    Ok((dump(&doc), marks))
}

/// Builds `play` both ways, checks that they agree, and returns the result.
fn both<'t>(
    arena: &'t Bump,
    names: &'t NameTable,
    play: &dyn Fn(&mut dyn Receiver<'t>) -> Result<(), XsltError>,
) -> Built {
    // First, so that its names are new to the table.
    let whole = build(arena, names, true, play);
    let events = build(arena, names, false, play);
    assert_eq!(events, whole);
    whole
}

fn element(out: &mut dyn Receiver<'_>, name: &Name) -> Result<(), XsltError> {
    out.start_element(name, None, false)
}

/// An element that needs no fixup between two that declare: its scope is
/// opened and closed with it, so what its siblings and its children see is
/// what its parent declared.
#[test]
fn an_unqualified_child_between_namespaced_siblings() {
    let (arena, names) = (Bump::new(), NameTable::new());
    let (tree, _) = both(&arena, &names, &|out| {
        element(out, &Name::qualified("p", "r", "urn:p"))?;
        for uri in ["urn:a", "urn:b"] {
            element(out, &Name::qualified("q", "s", uri))?;
            out.end_element()?;
            element(out, &Name::local("plain"))?;
            out.attribute(&Name::local("k"), "1", None)?;
            // Still `p` of the root, not a new declaration.
            element(out, &Name::qualified("p", "in", "urn:p"))?;
            out.end_element()?;
            out.end_element()?;
        }
        out.end_element()
    })
    .unwrap();
    assert_eq!(
        tree.iter().filter(|line| line.contains("own[p=")).count(),
        1,
        "{tree:#?}"
    );
    assert_eq!(tree.iter().filter(|l| l.contains("own[q=")).count(), 2);
}

/// `xmlns=""` is written where a default namespace is in scope, and only there.
#[test]
fn an_unqualified_child_resets_a_default_namespace() {
    let (arena, names) = (Bump::new(), NameTable::new());
    let (tree, _) = both(&arena, &names, &|out| {
        element(out, &Name::qualified("", "r", "urn:d"))?;
        element(out, &Name::local("reset"))?;
        element(out, &Name::local("below"))?;
        out.end_element()?;
        out.end_element()?;
        out.end_element()
    })
    .unwrap();
    assert!(tree[2].contains("<|reset|> own[=]"), "{tree:#?}");
    assert!(tree[3].contains("<|below|> own[]"), "{tree:#?}");
}

/// Last wins by expanded name: the later value in the earlier place, with the
/// earlier prefix.
#[test]
fn a_duplicate_attribute_keeps_its_place_and_prefix() {
    let (arena, names) = (Bump::new(), NameTable::new());
    let (tree, _) = both(&arena, &names, &|out| {
        element(out, &Name::local("e"))?;
        out.attribute(&Name::qualified("p", "a", "urn:p"), "first", None)?;
        out.attribute(&Name::local("a"), "other", None)?;
        out.attribute(&Name::qualified("q", "a", "urn:p"), "last", None)?;
        out.attribute(&Name::local("a"), "", None)?;
        out.end_element()
    })
    .unwrap();
    assert_eq!(tree[2].trim(), "@p|a|urn:p = \"last\"");
    assert_eq!(tree[3].trim(), "@|a| = \"\"");
    assert_eq!(tree.len(), 6, "{tree:#?}");
}

/// An attribute may be set any number of times before its start tag is passed
/// on: the values are the last ones set, empty ones included, and the space
/// the others took is used again.
#[test]
fn replaced_values_do_not_pile_up() {
    let (arena, names) = (Bump::new(), NameTable::new());
    let builder = ResultBuilder::new(&arena, &names, None).expect("builder");
    let mut out = ComplexContentNormalizer::new(builder).sending_whole_start_tags();
    out.start_document().unwrap();
    element(&mut out, &Name::local("e")).unwrap();
    let mut random = Random(0x2545_F491_4F6C_DD1D);
    let mut last = vec![None; 8];
    let mut most = 0;
    for step in 0..20_000 {
        let which = random.below(last.len());
        let length = match random.below(4) {
            0 => 0,
            1 => random.below(20),
            _ => random.below(2_000),
        };
        let value = char::from(b'a' + (step % 26) as u8)
            .to_string()
            .repeat(length);
        out.attribute(&Name::local(&format!("a{which}")), &value, None)
            .unwrap();
        last[which] = Some(value);
        most = most.max(out.values.capacity());
    }
    // Twenty megabytes were set, at most 16 KB at a time are in use.
    assert!(most < 128 * 1024, "{most} bytes for the values");
    out.end_element().unwrap();
    out.end_document().unwrap();
    let doc = out.into_inner().finish().expect("finish");
    let mut attribute = doc.create_navigator();
    assert!(attribute.move_to_first_child() && attribute.move_to_first_attribute());
    for _ in 0..last.len() {
        let which: usize = attribute.local_name()[1..].parse().unwrap();
        assert_eq!(Some(attribute.value()), last[which].take());
        attribute.move_to_next_attribute();
    }
    assert!(last.iter().all(Option::is_none));
}

/// The destination's name table lives as long as the compiled stylesheet, so
/// it is given only names that are in the tree: not the prefixes of attributes
/// that only replace the value of an earlier one.
#[test]
fn a_replaced_name_is_not_kept() {
    let (arena, names) = (Bump::new(), NameTable::new());
    let build_with = |replacements: usize| {
        build(&arena, &names, true, &|out| {
            element(out, &Name::local("e"))?;
            out.attribute(&Name::qualified("p", "a", "urn:x"), "first", None)?;
            for n in 0..replacements {
                let name = Name::qualified(&format!("p{n}"), "a", "urn:x");
                out.attribute(&name, "later", None)?;
            }
            out.end_element()
        })
        .unwrap()
    };
    build_with(0);
    let held = names.len();
    let (tree, _) = build_with(100);
    assert_eq!(names.len(), held);
    assert_eq!(tree[2].trim(), "@p|a|urn:x = \"later\"");
}

/// The ids a literal name was compiled with are used in their own table only.
#[test]
fn the_ids_of_another_table_are_not_used() {
    let (arena, names, other) = (Bump::new(), NameTable::new(), NameTable::new());
    other.add("shifts-every-later-id");
    let foreign = Name::interned(&other, "p", "foreign", "urn:p");
    let own = Name::interned(&names, "p", "own", "urn:p");
    let (tree, _) = both(&arena, &names, &|out| {
        element(out, &foreign)?;
        element(out, &own)?;
        out.end_element()?;
        out.end_element()
    })
    .unwrap();
    assert!(tree[1].contains("<p|foreign|urn:p>"), "{tree:#?}");
    assert!(tree[2].contains("<p|own|urn:p>"), "{tree:#?}");
}

/// A builder over a schema set is sent the events, whatever was asked for.
#[test]
fn a_typed_tree_is_built_from_events() {
    let (arena, set) = (Bump::new(), xsd_schema::SchemaSet::new());
    let builder = ResultBuilder::new(&arena, &set.name_table, Some(&set)).expect("builder");
    let out = ComplexContentNormalizer::new(builder).sending_whole_start_tags();
    assert!(out.whole_tags.is_none());
}

// ── Random scripts ───────────────────────────────────────────────────────

/// One event of a random script.
#[derive(Clone, Debug)]
enum Op {
    Element(usize),
    ElementLike(usize),
    EndElement,
    Document,
    EndDocument,
    NoInherit,
    Namespace(usize),
    Attribute(usize, usize),
    Text(usize, bool),
    Comment,
    Pi,
    Atomic,
    Item(usize),
    Copy(usize, bool, bool),
}

/// xorshift: the scripts are the same on every run.
struct Random(u64);

impl Random {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) as usize % n
    }
}

const NAMES: [(&str, &str, &str); 9] = [
    ("", "a", ""),
    ("", "b", ""),
    ("", "a", "urn:d"),
    ("", "a", "urn:e"),
    ("p", "a", "urn:p"),
    ("p", "a", "urn:q"),
    ("q", "b", "urn:p"),
    ("ns0", "a", "urn:p"),
    ("xml", "id", XML),
];
const BINDINGS: [(&str, &str); 7] = [
    ("p", "urn:p"),
    ("p", "urn:q"),
    ("q", "urn:q"),
    ("", "urn:d"),
    ("", "urn:e"),
    ("", ""),
    ("ns0", "urn:z"),
];
const VALUES: [&str; 5] = ["", "i1", "i2", "t", "two words"];

/// A script whose containers nest. `wild` scripts may put any event anywhere,
/// so most end in an error; the others keep attributes and namespaces in start
/// tags.
fn script(random: &mut Random, nodes: usize, wild: bool) -> Vec<Op> {
    let mut ops = Vec::new();
    // `true` for an element.
    let mut open: Vec<bool> = Vec::new();
    let mut in_tag = false;
    for _ in 0..random.below(40) + 5 {
        let tag = (in_tag && random.below(2) == 0) || (wild && random.below(12) == 0);
        if tag {
            ops.push(match random.below(5) {
                0 => Op::NoInherit,
                1 => Op::Namespace(random.below(BINDINGS.len())),
                _ => Op::Attribute(random.below(NAMES.len()), random.below(VALUES.len())),
            });
            continue;
        }
        let op = match random.below(14) {
            // `xml:id` is an attribute's name only.
            0..=3 => Op::Element(random.below(NAMES.len() - 1)),
            4 => Op::ElementLike(random.below(nodes)),
            5 | 6 => match open.last() {
                Some(true) => Op::EndElement,
                Some(false) => Op::EndDocument,
                None => continue,
            },
            7 => Op::Document,
            8 => Op::Text(random.below(VALUES.len()), random.below(4) == 0),
            9 => Op::Comment,
            10 => Op::Pi,
            11 => Op::Atomic,
            12 => Op::Item(random.below(nodes)),
            _ => Op::Copy(
                random.below(nodes),
                random.below(2) == 0,
                random.below(2) == 0,
            ),
        };
        match op {
            Op::Element(_) | Op::ElementLike(_) => open.push(true),
            Op::Document => open.push(false),
            Op::EndElement | Op::EndDocument => {
                open.pop();
            }
            _ => {}
        }
        in_tag = matches!(op, Op::Element(_) | Op::ElementLike(_));
        ops.push(op);
    }
    while let Some(element) = open.pop() {
        ops.push(if element {
            Op::EndElement
        } else {
            Op::EndDocument
        });
    }
    ops
}

fn play<'t>(
    ops: &[Op],
    names: &[Name],
    nodes: &[Nav<'t>],
    out: &mut dyn Receiver<'t>,
) -> Result<(), XsltError> {
    for op in ops {
        match *op {
            Op::Element(name) => element(out, &names[name])?,
            Op::ElementLike(node) => out.start_element_like(&nodes[node])?,
            Op::EndElement => out.end_element()?,
            Op::Document => out.start_document()?,
            Op::EndDocument => out.end_document()?,
            Op::NoInherit => out.no_inherit_namespaces()?,
            Op::Namespace(binding) => {
                let (prefix, uri) = BINDINGS[binding];
                out.namespace(prefix, uri)?;
            }
            Op::Attribute(name, value) => out.attribute(&names[name], VALUES[value], None)?,
            Op::Text(text, disabled) => out.text(VALUES[text], disabled)?,
            Op::Comment => out.comment("c")?,
            Op::Pi => out.pi("t", "d")?,
            Op::Atomic => out.append_item(&XmlItem::Atomic(XmlValue::string("v")))?,
            Op::Item(node) => out.append_item(&XmlItem::Node(nodes[node].clone()))?,
            Op::Copy(node, namespaces, strip) => out.append_copy(
                &XmlItem::Node(nodes[node].clone()),
                if namespaces {
                    CopyNamespaces::All
                } else {
                    CopyNamespaces::FixupOnly
                },
                if strip {
                    CopyValidation::Strip
                } else {
                    CopyValidation::Preserve
                },
            )?,
        }
    }
    Ok(())
}

/// Every element of the document, the document node last.
fn elements<'t>(doc: &'t BufferDocument<'t>) -> Vec<Nav<'t>> {
    fn walk<'t>(nav: &Nav<'t>, out: &mut Vec<Nav<'t>>) {
        let mut child = nav.clone();
        if child.move_to_first_child() {
            loop {
                if child.node_type() == DomNodeType::Element {
                    out.push(child.clone());
                    walk(&child, out);
                }
                if !child.move_to_next_sibling() {
                    break;
                }
            }
        }
    }
    let mut out = Vec::new();
    walk(&doc.create_navigator(), &mut out);
    out
}

const SOURCE: &str = concat!(
    r#"<r a="1"><p:x xmlns:p="urn:p" p:k="2" xml:id="i1"><y xmlns="urn:d"><z xmlns=""/></y>"#,
    r#"<p:v xmlns:p="urn:q" xmlns:u="urn:u"/></p:x><!--c-->t<plain b="3" a="4">u<in/></plain></r>"#,
);

#[test]
fn random_scripts_build_the_same_tree() {
    let (arena, names, other) = (Bump::new(), NameTable::new(), NameTable::new());
    // One source over the destination's name table, one over another.
    other.add("shifts-every-later-id");
    let mut nodes = Vec::new();
    for table in [&names, &other] {
        let doc =
            BufferDocument::from_reader_default(SOURCE.as_bytes(), &arena, table).expect("source");
        nodes.extend(elements(arena.alloc(doc)));
    }
    // Half of the names carry their ids, as a compiled name does.
    let script_names: Vec<Name> = NAMES
        .iter()
        .enumerate()
        .map(|(i, (prefix, local, uri))| match i % 2 {
            0 => Name::interned(&names, prefix, local, uri),
            _ => Name::qualified(prefix, local, uri),
        })
        .collect();

    let mut random = Random(0x9E37_79B9_7F4A_7C15);
    let (mut built, mut failed) = (0, std::collections::BTreeSet::new());
    for round in 0..6_000 {
        let ops = script(&mut random, nodes.len(), round % 3 == 0);
        let (tree_arena, new_names) = (Bump::new(), NameTable::new());
        // The trees of a round go with it; the sources stay. Every other round
        // builds over a table that holds none of the names yet.
        let table = if round % 2 == 0 { &names } else { &new_names };
        let run = |whole| {
            build(&tree_arena, table, whole, &|out| {
                play(&ops, &script_names, &nodes, out)
            })
        };
        let (whole, events) = (run(true), run(false));
        assert_eq!(events, whole, "round {round}: {ops:#?}");
        match whole {
            Ok(_) => built += 1,
            Err(e) => {
                failed.insert(e.split(' ').next().unwrap_or_default().to_string());
            }
        }
    }
    // Not vacuous: most scripts build a tree, and the §5.7.1 errors occur.
    assert!(built > 2_000, "{built} trees built");
    for code in [
        codes::XTDE0410,
        codes::XTDE0420,
        codes::XTDE0430,
        codes::XTDE0440,
    ] {
        assert!(failed.contains(code), "{code} is not among {failed:?}");
    }
}
