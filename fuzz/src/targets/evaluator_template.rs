//! F-16: evaluator prompt templates.
//!
//! Rendering happens in the Python worker (`python/worker`), which reads the
//! same contract (`docs/contracts/evaluator-templates.json`); what Rust owns
//! is the refusal at write, so that is what this target holds to account.

use orrery_core::evaluator::template::{
    MAX_PATH_DEPTH, MAX_SEGMENT_LEN, MAX_VARIABLES, Piece, Root, parse, variables,
};

pub fn run(data: &[u8]) {
    let template = String::from_utf8_lossy(data);
    let Ok(pieces) = parse(&template) else {
        assert!(variables(&template).is_err());
        return;
    };
    let mut again = String::new();
    let mut count = 0;
    let mut last_was_text = false;
    for piece in &pieces {
        match piece {
            Piece::Text(text) => {
                assert!(!text.is_empty());
                assert!(!last_was_text, "text pieces are merged");
                assert!(!text.contains("{{"), "a tag left in text: {text:?}");
                again.push_str(text);
                last_was_text = true;
            }
            Piece::Variable(variable) => {
                count += 1;
                assert!(Root::ALL.contains(&variable.root));
                assert!(variable.keys.len() <= MAX_PATH_DEPTH);
                assert!(variable.keys.iter().all(|key| {
                    !key.is_empty()
                        && key.len() <= MAX_SEGMENT_LEN
                        && !key.contains(['.', '{', '}'])
                        && !key.contains(char::is_whitespace)
                }));
                again.push_str(&format!("{{{{{variable}}}}}"));
                last_was_text = false;
            }
        }
    }
    assert!(count <= MAX_VARIABLES);
    assert_eq!(variables(&template).unwrap().len(), count);
    // Printing the pieces gives a template that means the same.
    assert_eq!(parse(&again).as_ref(), Ok(&pieces), "{again:?}");
}
