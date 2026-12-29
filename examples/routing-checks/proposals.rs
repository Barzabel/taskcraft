// Standalone checks of the reviewed fragments in routing-cases.json.
// Only the local examples are compiled. Model replies are never executed.

fn inspect(is_file: bool, bytes: u64) -> Result<Option<u64>, ()> {
    if !is_file || bytes > 4096 {
        return Ok(None);
    }
    Ok(Some(bytes))
}

#[test]
fn route_02_inclusive_limit() {
    for size in [0, 4095, 4096, 4097, u64::MAX] {
        assert_eq!(inspect(false, size), Ok(None));
        assert_eq!(inspect(true, size), Ok((size <= 4096).then_some(size)));
    }
}

struct Node {
    is_mask: bool,
    show_mask: bool,
}

struct Doc(Vec<Node>);

impl Doc {
    fn node(&self, id: usize) -> Option<&Node> {
        self.0.get(id)
    }
}

fn enabled(doc: &Doc, ids: &[usize]) -> bool {
    !ids.is_empty() && ids.iter().all(|i| doc.node(*i).is_some_and(|n| n.is_mask))
}

#[test]
fn route_06_nonempty_selection_of_existing_masks() {
    let mask = |is_mask| Node {
        is_mask,
        show_mask: false,
    };
    let doc = Doc(vec![mask(true), mask(true), mask(false)]);
    assert!(!enabled(&doc, &[]));
    assert!(!enabled(&doc, &[3]));
    assert!(!enabled(&doc, &[0, 3]));
    assert!(!enabled(&doc, &[0, 2]));
    assert!(enabled(&doc, &[0]));
    assert!(enabled(&doc, &[1, 0]));
}

#[derive(Debug, PartialEq)]
struct Holder {
    instance: String,
}

fn foreign(holder: Result<Option<Holder>, ()>, own: Option<&str>) -> Result<Option<Holder>, ()> {
    match holder {
        Ok(Some(h)) if own != Some(h.instance.as_str()) => Ok(Some(h)),
        Err(()) => Err(()),
        _ => Ok(None),
    }
}

#[test]
fn route_14_unknown_owner_cannot_hide_a_lock() {
    let alice = || {
        Ok(Some(Holder {
            instance: "a".into(),
        }))
    };
    assert_eq!(foreign(alice(), None), alice());
    assert_eq!(foreign(alice(), Some("a")), Ok(None));
    assert_eq!(foreign(alice(), Some("b")), alice());
}

fn assign(node: &mut Node, show_new_masks: bool) {
    if !node.is_mask {
        node.show_mask |= show_new_masks;
        node.is_mask = true;
    }
}

#[test]
fn route_18_all_mask_states() {
    for is_mask in [false, true] {
        for show_mask in [false, true] {
            for new in [false, true] {
                let mut node = Node { is_mask, show_mask };
                assign(&mut node, new);
                let expected = show_mask || (!is_mask && new);
                assert!(node.is_mask);
                assert_eq!(node.show_mask, expected);
                assign(&mut node, !new);
                assert_eq!(node.show_mask, expected);
            }
        }
    }
}
