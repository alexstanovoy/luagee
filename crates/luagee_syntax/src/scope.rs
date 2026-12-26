//! Lexical scope index mapping active local declarations to their innermost binding in `O(log n)` time.

use std::collections::BTreeMap;

use luagee_core::work::{Work, WorkSink};

use crate::ast::Name;

/// Every active local declaration of every enclosing function, keyed by name, innermost last.
///
/// A lookup finds the innermost declaration in `O(log names)` regardless of how many locals or enclosing functions are
/// active, preventing quadratic compilation time on deeply nested scopes.
pub struct ScopeIndex<T> {
    by_name: BTreeMap<Name, Vec<T>>,
}

impl<T> Default for ScopeIndex<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> ScopeIndex<T> {
    #[must_use]
    pub fn new() -> Self {
        ScopeIndex {
            by_name: BTreeMap::new(),
        }
    }

    /// Declares `name`, shadowing every earlier active declaration of the same name.
    pub fn declare(&mut self, name: &Name, entry: T, work: &mut impl WorkSink) {
        work.visit(Work::Names, 1);
        match self.by_name.get_mut(name) {
            Some(entries) => entries.push(entry),
            None => {
                self.by_name.insert(name.clone(), vec![entry]);
            }
        }
    }

    /// Ends the innermost declaration of `name`, exposing any shadowed outer declaration.
    pub fn end(&mut self, name: &Name, work: &mut impl WorkSink) {
        work.visit(Work::Names, 1);
        let entries = self
            .by_name
            .get_mut(name)
            .expect("an ending declaration was declared");
        entries.pop();
        if entries.is_empty() {
            self.by_name.remove(name);
        }
    }

    /// Returns the innermost active declaration of `name`, or `None` if it resolves as a global.
    #[must_use]
    pub fn innermost(&self, name: &Name) -> Option<&T> {
        self.by_name.get(name).and_then(|entries| entries.last())
    }
}
