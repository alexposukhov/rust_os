//! Kernel tasks with cooperative round-robin switching.
//! Design decision: tasks are ring-0 threads that share the address space.
//! A switch only saves callee-saved registers + RSP (`switchContext`), which
//! keeps it ~15 lines of assembly. Tasks give up the CPU via `yieldNow`
//! (the console input loop and `sleepTicks` do this automatically).

use crate::interrupts;
use crate::sync::Global;
use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::arch::global_asm;

const STACK_SIZE: usize = 32 * 1024;

#[derive(Clone, Copy, PartialEq)]
pub enum State {
    Ready,
    Running,
    Dead,
}

pub struct Task {
    pub id: usize,
    pub name: String,
    pub state: State,
    rsp: usize,
    #[allow(dead_code)]
    stack: Vec<u8>, // owns the stack memory; freed when the task is reaped
    entry: Option<fn(usize)>,
    arg: usize,
}

struct Sched {
    tasks: Vec<Box<Task>>,
    currentId: usize,
    nextId: usize,
}

static SCHED: Global<Sched> = Global::new(Sched { tasks: Vec::new(), currentId: 0, nextId: 1 });

global_asm!(
    r#"
.section .text
.global switchContext
switchContext:
    pushq %rbp
    pushq %rbx
    pushq %r12
    pushq %r13
    pushq %r14
    pushq %r15
    movq %rsp, (%rdi)
    movq %rsi, %rsp
    popq %r15
    popq %r14
    popq %r13
    popq %r12
    popq %rbx
    popq %rbp
    ret
"#,
    options(att_syntax)
);

extern "C" {
    fn switchContext(oldRsp: *mut usize, newRsp: usize);
}

/// Registers the currently running boot context as task 0 ("shell").
pub fn init() {
    SCHED.get().tasks.push(Box::new(Task {
        id: 0,
        name: String::from("shell"),
        state: State::Running,
        rsp: 0,
        stack: Vec::new(),
        entry: None,
        arg: 0,
    }));
}

extern "C" fn taskMain() -> ! {
    interrupts::enable();
    let (entry, arg) = {
        let s = SCHED.get();
        let cur = s.currentId;
        match s.tasks.iter().find(|t| t.id == cur) {
            Some(t) => (t.entry, t.arg),
            None => (None, 0),
        }
    };
    if let Some(f) = entry {
        f(arg);
    }
    exitCurrent()
}

fn exitCurrent() -> ! {
    let was = interrupts::disable();
    {
        let s = SCHED.get();
        let cur = s.currentId;
        if let Some(t) = s.tasks.iter_mut().find(|t| t.id == cur) {
            t.state = State::Dead;
        }
    }
    interrupts::restore(was);
    loop {
        yieldNow();
        interrupts::waitForInterrupt();
    }
}

pub fn spawn(name: &str, entry: fn(usize), arg: usize) -> usize {
    let was = interrupts::disable();
    let s = SCHED.get();
    let id = s.nextId;
    s.nextId += 1;
    let mut stack = vec![0u8; STACK_SIZE];
    let top = (stack.as_mut_ptr() as usize + STACK_SIZE) & !15;
    let rsp = top - 64;
    // Initial frame popped by switchContext: r15 r14 r13 r12 rbx rbp, then the
    // return address (taskMain) and a fake caller slot so that taskMain sees
    // RSP = 8 (mod 16) exactly as after a `call`.
    // SAFETY: rsp..top lies inside the freshly allocated stack buffer.
    unsafe {
        let p = rsp as *mut u64;
        for i in 0..6 {
            p.add(i).write(0);
        }
        p.add(6).write(taskMain as *const () as usize as u64);
        p.add(7).write(0);
    }
    s.tasks.push(Box::new(Task {
        id,
        name: String::from(name),
        state: State::Ready,
        rsp,
        stack,
        entry: Some(entry),
        arg,
    }));
    interrupts::restore(was);
    id
}

/// Switches to the next ready task (if any) and returns when rescheduled.
pub fn yieldNow() {
    let was = interrupts::disable();
    let switchPair = {
        let s = SCHED.get();
        let cur = s.currentId;
        // Reap dead tasks (never the one we are running on).
        s.tasks.retain(|t| t.state != State::Dead || t.id == cur);
        let n = s.tasks.len();
        match s.tasks.iter().position(|t| t.id == cur) {
            None => None,
            Some(curIdx) => {
                let mut pick = None;
                for k in 1..n {
                    let idx = (curIdx + k) % n;
                    if s.tasks[idx].state == State::Ready {
                        pick = Some(idx);
                        break;
                    }
                }
                match pick {
                    None => None,
                    Some(idx) => {
                        if s.tasks[curIdx].state == State::Running {
                            s.tasks[curIdx].state = State::Ready;
                        }
                        s.tasks[idx].state = State::Running;
                        s.currentId = s.tasks[idx].id;
                        let newRsp = s.tasks[idx].rsp;
                        Some((&mut s.tasks[curIdx].rsp as *mut usize, newRsp))
                    }
                }
            }
        }
    };
    if let Some((oldSlot, newRsp)) = switchPair {
        // SAFETY: oldSlot points into a boxed Task (stable address) and newRsp
        // is a stack prepared by `spawn` or saved by an earlier switch.
        unsafe { switchContext(oldSlot, newRsp) };
    }
    interrupts::restore(was);
}

/// Marks a task dead; its stack is freed on the next reschedule.
pub fn kill(id: usize) -> bool {
    let was = interrupts::disable();
    let s = SCHED.get();
    let cur = s.currentId;
    let mut done = false;
    if id != 0 && id != cur {
        if let Some(t) = s.tasks.iter_mut().find(|t| t.id == id) {
            t.state = State::Dead;
            done = true;
        }
    }
    interrupts::restore(was);
    done
}

pub fn list() -> Vec<(usize, String, &'static str)> {
    let was = interrupts::disable();
    let s = SCHED.get();
    let out = s
        .tasks
        .iter()
        .map(|t| {
            let label = match t.state {
                State::Ready => "ready",
                State::Running => "running",
                State::Dead => "dead",
            };
            (t.id, t.name.clone(), label)
        })
        .collect();
    interrupts::restore(was);
    out
}

pub fn sleepTicks(count: u64) {
    let end = interrupts::ticks() + count;
    while interrupts::ticks() < end {
        yieldNow();
        interrupts::waitForInterrupt();
    }
}

pub fn uptimeSeconds() -> u64 {
    interrupts::ticks() / interrupts::TICK_HZ
}
