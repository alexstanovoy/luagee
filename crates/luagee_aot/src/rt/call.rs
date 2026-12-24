//! Dynamic calls: arguments on the stack, results in their place.

use super::error::{Kind, R, Thrown};
use super::value::{NIL, Value};
use super::{CALL, CALL_DEPTH, Tm, Vm};

/// `n` values at `stack[base..]`: a call's arguments, then its results.
#[derive(Clone, Copy, Debug)]
pub struct Args {
    pub base: usize,
    pub n: usize,
}

/// A function called through its value: itself, for what it captured, and its arguments. The results replace the
/// arguments; their count is returned.
pub type Entry = fn(&mut Vm, Value, Args) -> R<usize>;

/// A function called through its value with at most three arguments, for its first result: all in registers. The last
/// parameter says how many arguments there are; the others are nil.
pub type Quick = fn(&mut Vm, Value, Value, Value, Value, u32) -> R<Value>;

/// [`Quick`] by way of the stack: for library functions and those that take any number of arguments.
pub fn spill(vm: &mut Vm, me: Value, x: Value, y: Value, z: Value, n: u32) -> R<Value> {
    let a = Args {
        n: n as usize,
        ..vm.args(&[x, y, z])?
    };
    let n = vm.call(me, a)?;
    Ok(vm.result(a, n))
}

/// The entry of a reserved function not made yet, and of one that is gone.
pub(super) fn unset(_: &mut Vm, _: Value, _: Args) -> R<usize> {
    unreachable!("a function called before it was made or after it was collected")
}

impl Vm {
    /// Puts values on the stack for a call.
    #[inline(always)]
    pub fn args(&mut self, values: &[Value]) -> R<Args> {
        self.reserve(values.len())?;
        let base = self.top;
        self.stack[base..base + values.len()].copy_from_slice(values);
        Ok(Args {
            base,
            n: values.len(),
        })
    }

    /// Calls a value with arguments at the top of the stack.
    #[inline(always)]
    pub fn call(&mut self, f: Value, a: Args) -> R<usize> {
        if !f.is_func() {
            return self.call_value(f, a);
        }
        self.top = a.base + a.n;
        let n = (self.funcs[f.at()].entry)(self, f, a);
        self.top = a.base;
        n
    }

    /// Calls a value with at most three arguments for its first result.
    #[inline(always)]
    pub fn quick(&mut self, f: Value, x: Value, y: Value, z: Value, n: u32) -> R<Value> {
        if !f.is_func() {
            return spill(self, f, x, y, z, n);
        }
        (self.funcs[f.at()].quick)(self, f, x, y, z, n)
    }

    #[cold]
    #[inline(never)]
    fn call_value(&mut self, f: Value, a: Args) -> R<usize> {
        self.top = a.base;
        let (f, a) = self.callable(f, a)?;
        self.call(f, a)
    }

    /// The function a call of any value goes to, and its arguments: `__call` gets the value before the others.
    pub(super) fn callable(&mut self, mut f: Value, mut a: Args) -> R<(Value, Args)> {
        for _ in 0..100 {
            if f.is_func() {
                return Ok((f, a));
            }
            let handler = self.metamethod(f, Tm::Call);
            if handler == NIL {
                let message = format!("attempt to call a {} value", f.type_name());
                return Err(self.not_called(&message));
            }
            self.reserve(a.base + a.n + 1 - self.top.min(a.base))?;
            self.stack.copy_within(a.base..a.base + a.n, a.base + 1);
            self.stack[a.base] = f;
            a.n += 1;
            f = handler;
        }
        Err(self.not_called("loop in __call"))
    }

    fn not_called(&mut self, message: &str) -> Thrown {
        let thrown = self.error(message);
        if self.is_spent() {
            return thrown;
        }
        self.thrown(Kind::NotCallable)
    }

    /// A call from the runtime itself, one level deeper.
    pub fn nested(&mut self, f: Value, a: Args) -> R<usize> {
        let depth = self.depth;
        if depth >= CALL_DEPTH {
            return Err(Thrown);
        }
        self.depth = depth + CALL;
        self.entered(f);
        let n = self.call(f, a);
        self.left(&n);
        self.depth = depth;
        n
    }

    /// The first result of a nested call; its errors get no position.
    pub fn invoke(&mut self, f: Value, values: &[Value]) -> R<Value> {
        self.nested_quick(f, values).map_err(|e| self.nowhere(e))
    }

    /// The first result of a call with at most three arguments, one level deeper.
    #[inline]
    pub fn nested_quick(&mut self, f: Value, values: &[Value]) -> R<Value> {
        let depth = self.depth;
        if depth >= CALL_DEPTH {
            return Err(Thrown);
        }
        let value = |i: usize| values.get(i).copied().unwrap_or(NIL);
        self.depth = depth + CALL;
        self.entered(f);
        let result = self.quick(f, value(0), value(1), value(2), values.len() as u32);
        self.left(&result);
        self.depth = depth;
        result
    }

    /// The first of a call's results.
    #[inline(always)]
    pub fn result(&self, a: Args, n: usize) -> Value {
        if n > 0 { self.stack[a.base] } else { NIL }
    }

    /// The first `K` of a call's results, nil where it had fewer.
    #[inline(always)]
    pub fn results<const K: usize>(&self, a: Args, n: usize) -> [Value; K] {
        // A few values one by one are quicker than a copy of any length.
        std::array::from_fn(|i| if i < n { self.stack[a.base + i] } else { NIL })
    }

    /// Argument `i`, nil when missing.
    #[inline(always)]
    pub fn arg(&self, a: Args, i: usize) -> Value {
        if i < a.n { self.stack[a.base + i] } else { NIL }
    }

    /// The arguments (or results) themselves.
    #[inline(always)]
    pub fn values(&self, a: Args) -> &[Value] {
        &self.stack[a.base..a.base + a.n]
    }

    /// Returns values from an [`Entry`].
    #[inline(always)]
    pub fn ret(&mut self, a: Args, values: &[Value]) -> R<usize> {
        self.stack[a.base..a.base + values.len()].copy_from_slice(values);
        Ok(values.len())
    }

    /// Returns any number of values from an [`Entry`].
    pub fn ret_many(&mut self, a: Args, values: &[Value]) -> R<usize> {
        let end = a.base + values.len();
        if end + super::MARGIN > self.stack.len() {
            self.stretch(end)?;
        }
        self.ret(a, values)
    }
}
