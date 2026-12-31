//! What made compiled code go on in the evaluator, in words: which place holds what the compiler did not reckon with, since
//! when, and how many functions that takes along. For whoever wonders why a program became slower.

use luagee_core::{chunk_id, shown};

use super::Vm;
use super::error::Site;
use super::facts::{Broken, Known};
use super::value::Value;

/// What is told of it.
#[derive(Debug, Default)]
pub(crate) enum Explaining {
    #[default]
    Off,
    /// At once, on the error output.
    Printing,
    /// To a host, when it asks.
    Noting(Vec<String>),
}

impl Explaining {
    #[inline(always)]
    pub fn is_on(&self) -> bool {
        !matches!(self, Explaining::Off)
    }
}

impl Vm {
    /// Notes where a value is about to be stored, for as long as somebody wants to know.
    #[inline(always)]
    pub(super) fn storing_at(&mut self, site: &Site) {
        if self.x.explaining.is_on() && site.line != 0 {
            self.trace_here(site);
        }
    }

    /// Something was as the compiler took it to be until now. `functions` of the program run in the evaluator since.
    #[cold]
    pub(super) fn explain(&mut self, what: &Broken, functions: usize) {
        let was: Vec<String> = what.was.iter().map(|known| self.known(known)).collect();
        let name = |name: Value| shown(self.bytes(name, &mut [0; 8]));
        let place = match (what.place, what.name) {
            ("global", Some(own)) => format!("global `{}`", name(own)),
            (place, Some(own)) => format!("{place} `{}`", name(own)),
            (place, None) => place.to_owned(),
        };
        let was = match was.is_empty() {
            true => "nothing".to_owned(),
            false => was.join(" or "),
        };
        let site = self.traced_at();
        let at = match site.line {
            0 => " by the host".to_owned(),
            _ => {
                let position = self.position(&site);
                let position = String::from_utf8_lossy(&position);
                format!(" at {}", position.trim_end_matches(": "))
            }
        };
        let run = if functions == 1 {
            "function now runs"
        } else {
            "functions now run"
        };
        self.tell(format!(
            "{place} was {was}, set to {}{at}; {functions} {run} in the evaluator",
            self.shown_value(what.value),
        ));
    }

    /// A function that was compiled to run once is called again.
    #[cold]
    pub(super) fn explain_another_run(&mut self, proto: u32) {
        let function = self.known(&Known::Function(proto));
        self.tell(format!(
            "{function} was compiled to run once and is called again; from now on it runs in the evaluator"
        ));
    }

    fn tell(&mut self, text: String) {
        match &mut self.x.explaining {
            Explaining::Off => {}
            Explaining::Printing => eprintln!("luagee: {text}"),
            Explaining::Noting(texts) => texts.push(text),
        }
    }

    fn shown_value(&self, value: Value) -> String {
        if value.is_num() || value.is_str() {
            return self.known(&Known::Exactly(value));
        }
        let func = value.is_func().then(|| &self.funcs[value.at()]);
        match func {
            Some(func) if !func.fresh && (func.proto as usize) < self.x.program.protos.len() => {
                self.known(&Known::Function(func.proto))
            }
            _ => article(value.type_name()),
        }
    }

    fn known(&self, known: &Known) -> String {
        match known {
            Known::Kind(name) => article(name),
            Known::Exactly(value) if value.is_str() => {
                format!("\"{}\"", shown(self.bytes(*value, &mut [0; 8])))
            }
            Known::Exactly(value) => value.f().to_string(),
            Known::Function(proto) => match self.x.program.protos.get(*proto as usize) {
                Some(proto) => {
                    let source = chunk_id(self.x.program.texts.get(proto.source));
                    format!("a function of {source}:{}", proto.line)
                }
                None => article("function"),
            },
            Known::Library(library, name) => match *library {
                "_G" | "" => format!("the library's `{name}`"),
                _ => format!("the library's `{library}.{name}`"),
            },
        }
    }
}

fn article(kind: &str) -> String {
    match kind {
        "nil" => "nil".to_owned(),
        "userdata" => "userdata".to_owned(),
        _ => format!("a {kind}"),
    }
}
