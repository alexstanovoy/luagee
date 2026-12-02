use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::proto::{Op, ProtoTemplate};
use crate::{Error, Keys, Limit, Limits, Lua, ResumeOutcome};

use super::cont::CallStep;
use super::ops::RunState;
use super::{AotStep, Exec, GcStress, LuaError, Value, Vm};

const KEYS: Keys = Keys {
    hash: [17, 19],
    random: 0,
};

fn compile_template(lua: &mut Lua, source: &[u8], chunk: &str) -> Arc<ProtoTemplate> {
    let vm = lua.vm();
    let limits = vm.limits;
    let parsed = crate::parser::parse(
        source,
        limits.syntax_depth,
        limits.string_length,
        limits.memory - vm.memory(),
        &mut vm.heap.fuel,
    )
    .unwrap_or_else(|_| panic!("can parse {chunk}"));
    crate::compiler::compile(
        parsed,
        chunk.into(),
        &mut vm.heap,
        limits.syntax_depth,
        limits.function_upvalues,
    )
    .unwrap_or_else(|_| panic!("can compile {chunk}"))
}

fn instantiate(lua: &mut Lua, template: Arc<ProtoTemplate>, name: &[u8]) -> Value {
    let vm = lua.vm();
    let source = vm.heap.intern(name).unwrap();
    let function = vm.instantiate_template(template, source).unwrap();
    vm.to_value(function)
}

#[test]
fn shared_template_links_constants_and_caches_in_each_vm() {
    let mut first = Lua::new(Limits::DEFAULT, KEYS).unwrap();
    let mut second = Lua::new(
        Limits::DEFAULT,
        Keys {
            hash: [31, 79],
            random: 1,
        },
    )
    .unwrap();
    // Give the receiving heap different string indexes.
    let _ = second.string(b"padding in receiving VM").unwrap();
    let template = compile_template(
        &mut first,
        b"return function() return x, 'literal' end",
        "shared",
    );
    let exercise = |lua: &mut Lua, number| {
        lua.set_global("x", Value::Number(number)).unwrap();
        let root = instantiate(lua, template.clone(), b"@shared");
        let closure = lua.call(root, &[]).unwrap()[0];
        lua.pin(closure).unwrap();
        lua.collect().unwrap();
        let Value::Function(id) = closure else {
            panic!("nested closure")
        };
        let proto = lua.vm_ref().frame_proto(id.0.to_local()).clone();
        let [value, literal] = lua.call(closure, &[]).unwrap()[..] else {
            panic!("two results")
        };
        assert_eq!(value, Value::Number(number));
        assert_eq!(lua.bytes(literal), Some(&b"literal"[..]));
        proto
    };
    let left = exercise(&mut first, 41.0);
    let right = exercise(&mut second, 42.0);
    assert!(Arc::ptr_eq(&left.template, &right.template));
    assert_ne!(left.constants, right.constants);
    left.caches[0].store(u32::MAX, Ordering::Relaxed);
    assert_ne!(right.caches[0].load(Ordering::Relaxed), u32::MAX);
}

#[test]
fn linked_literals_respect_the_receiving_vms_string_limit() {
    let mut compiler = Lua::new(Limits::DEFAULT, KEYS).unwrap();
    let template = compile_template(
        &mut compiler,
        b"return function() return 'a string longer than sixteen bytes' end",
        "shared",
    );
    let mut receiver = Lua::new(
        Limits::DEFAULT.with_string_length(Limits::MIN_STRING_LENGTH),
        KEYS,
    )
    .unwrap();
    let vm = receiver.vm();
    let source = vm.heap.intern(b"@shared").unwrap();
    let Err(LuaError::Runtime(thrown)) = vm.instantiate_template(template, source) else {
        panic!("linking must refuse the oversized literal in the nested function");
    };
    assert_eq!(vm.bytes(thrown.value), Some(&b"string length overflow"[..]));
}

#[test]
fn failed_template_reservation_keeps_the_existing_memory_charge() {
    let mut compiler = Lua::new(Limits::DEFAULT, KEYS).unwrap();
    let template = compile_template(&mut compiler, b"return 42", "shared");
    let mut receiver = Lua::new(Limits::DEFAULT.with_memory(usize::MAX), KEYS).unwrap();
    let vm = receiver.vm();
    let source = vm.heap.intern(b"@shared").unwrap();
    vm.userdata((), None, 0).unwrap();
    let amount = usize::MAX - vm.memory() - crate::heap::USERDATA_SIZE - 64;
    vm.userdata((), None, amount).unwrap();
    let before = vm.memory();
    assert_eq!(before, usize::MAX - 64);
    assert!(matches!(
        vm.instantiate_template(template, source),
        Err(LuaError::Limit(Limit::Memory))
    ));
    assert_eq!(vm.memory(), before);
}

static ENTERED: AtomicUsize = AtomicUsize::new(0);

fn compile_prefix(vm: &mut Vm, mut pc: usize) -> Result<AotStep, LuaError> {
    if pc != 0 {
        return Ok(AotStep::Interpret);
    }
    ENTERED.fetch_add(1, Ordering::Relaxed);
    let frame = *vm.frames.last().unwrap();
    let proto = vm.frame_proto(frame.function).clone();
    let mut state = RunState::new(vm);
    loop {
        vm.rt_safepoint(&mut state, &proto.code, pc)?;
        let op = proto.code[pc];
        pc += 1;
        match op {
            Op::GetUpvalue { a, upvalue } => {
                let cell = vm.frame_upvalues(frame.function)[usize::from(upvalue)];
                vm.stack[frame.base + usize::from(a)] = *vm.heap.cells.get(cell);
            }
            Op::Move { a, b } => {
                vm.stack[frame.base + usize::from(a)] = vm.stack[frame.base + usize::from(b)];
            }
            Op::Call {
                func,
                args,
                results,
            } => {
                vm.heap.fuel.left = state.fuel;
                return match vm.rt_call(&proto, frame, pc, (func, args, results), None)? {
                    CallStep::Frame => Ok(AotStep::Continue),
                    CallStep::Yielded => Ok(AotStep::Exit(Exec::Yielded)),
                    CallStep::Done => Ok(AotStep::Interpret),
                };
            }
            other => panic!("unexpected instruction in compiled prefix: {other:?}"),
        }
    }
}

#[test]
fn compiled_lua_frame_matches_interpreter_across_gc_call_yield_and_error() {
    const SOURCE: &[u8] = b"local kept = { n = 41 }
return function(target)
    local value = kept
    local fail = target(value)
    if fail then
        local named = marker
        named()
    end
    return value.n + marker, debug.traceback('where')
end";

    fn run(
        stress: GcStress,
        compiled: bool,
    ) -> (u64, u64, Vec<u8>, Result<Vec<Value>, Error>, u64) {
        let mut lua = Lua::new(Limits::DEFAULT, KEYS).unwrap();
        let mut template = compile_template(&mut lua, SOURCE, "backend");
        if compiled {
            Arc::get_mut(&mut Arc::get_mut(&mut template).unwrap().children[0])
                .unwrap()
                .aot = Some(compile_prefix);
        }
        let entry = instantiate(&mut lua, template, b"@backend");
        let function = lua.call(entry, &[]).unwrap()[0];
        lua.pin(function).unwrap();
        let envs = lua.exec("env", b"
            local meta = { __index = _G }
            return setmetatable({ marker = 1 }, meta), setmetatable({ marker = 2 }, meta), coroutine.yield
        ").unwrap();
        let [Value::Table(initial), Value::Table(updated), yield_fn] = envs[..] else {
            panic!("environments and yield")
        };
        lua.pin(updated.into()).unwrap();
        lua.set_env(function, initial).unwrap();
        let co = lua.create_thread(function).unwrap();
        lua.pin(co.into()).unwrap();
        lua.set_gc_stress(stress);
        let (yielded, yield_fuel) = lua.resume_thread(co, None, &[yield_fn]);
        let Ok(ResumeOutcome::Yielded(values)) = yielded else {
            panic!("expected yield: {yielded:?}")
        };
        let [Value::Table(value)] = values[..] else {
            panic!("captured table")
        };
        lua.collect().unwrap();
        let key = lua.string(b"n").unwrap();
        assert_eq!(lua.raw_get_unmetered(value, key), Ok(Value::Number(41.0)));

        lua.set_env(function, updated).unwrap();
        let (returned, resume_fuel) = lua.resume_thread(co, None, &[Value::Boolean(false)]);
        let Ok(ResumeOutcome::Returned(values)) = returned else {
            panic!("expected return: {returned:?}")
        };
        assert_eq!(values[0], Value::Number(43.0));
        let traceback = lua.bytes(values[1]).unwrap().to_vec();
        assert!(traceback.starts_with(b"where\nstack traceback:\n\tbackend:9:"));

        let truth = lua.load("true", b"return true").unwrap();
        let (error, error_fuel) = lua.call_with_budget(
            function,
            &[truth],
            Limits::DEFAULT.fuel_per_call,
            Limit::FuelPerCall,
            false,
        );
        assert!(matches!(&error, Err(Error::Runtime { message, traceback })
            if message.contains("local 'named'") && traceback == &["backend:7".to_owned()]));
        (yield_fuel, resume_fuel, traceback, error, error_fuel)
    }

    for stress in [GcStress::Off, GcStress::Full, GcStress::Incremental] {
        let interpreter = run(stress, false);
        let before = ENTERED.load(Ordering::Relaxed);
        let compiled = run(stress, true);
        assert_eq!(ENTERED.load(Ordering::Relaxed) - before, 2, "{stress:?}");
        assert_eq!(compiled, interpreter, "{stress:?}");
    }
}
