//! Wiring: which behaviour handles and sends which event, and answers and
//! puts which ask.
//!
//! It is read from the scripts, never declared beside them. Event and ask
//! names are string literals, so a walk over a script's syntax tree finds
//! every `send`, `send_to` and `ask` and the name it uses. What a handler
//! may send is what its own body sends plus what any function it may reach
//! sends. Reach is by name: a function mentions a name, and every function
//! or method of that name in the script or the modules it imports counts.
//! That errs towards more wiring, never less.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use nybl::parser::{AssignTarget, Expr, ExprKind, Stmt, StmtKind, VariantPayload, Visibility};
use serde::Serialize;

use crate::defs::{BehaviourDef, ModuleDef};
use crate::world::World;

/// What one script file says about wiring.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct FileWiring {
    /// The module paths its top-level `use` statements name, with the line.
    pub uses: Vec<(String, u32)>,
    /// Its top-level functions, methods and constants.
    functions: Vec<Function>,
}

/// One top-level function, method or constant.
#[derive(Clone, Debug, Default, PartialEq)]
struct Function {
    name: String,
    /// Every name its body mentions.
    mentions: BTreeSet<String>,
    sends: BTreeSet<String>,
    puts: BTreeSet<String>,
}

/// Read a script's wiring from its syntax tree. Returns it with every
/// problem found, as (line, message).
pub(crate) fn read(statements: &[Stmt]) -> (FileWiring, Vec<(u32, String)>) {
    let mut wiring = FileWiring::default();
    let mut problems = Vec::new();
    for statement in statements {
        let mut scan = Scan {
            found: Function::default(),
            problems: &mut problems,
        };
        let name = match &statement.kind {
            StmtKind::Use { path, .. } => {
                wiring.uses.push((path.clone(), statement.line));
                continue;
            }
            StmtKind::FnDecl { name, body, .. } => {
                scan.statements(body);
                name.as_str()
            }
            StmtKind::MethodDecl {
                method_name, body, ..
            } => {
                scan.statements(body);
                method_name.as_str()
            }
            // A constant may hold a function value.
            StmtKind::Let {
                name,
                value,
                is_const: true,
            } => {
                scan.expression(value);
                name.as_str()
            }
            // Any other top-level statement: kept under no name, and counted
            // as reached by everything.
            _ => {
                scan.statement(statement);
                ""
            }
        };
        scan.found.name = name.to_string();
        wiring.functions.push(scan.found);
    }
    (wiring, problems)
}

/// The names of a script's top-level `pub fn`s, with the line of each.
pub(crate) fn public_functions(statements: &[Stmt]) -> BTreeMap<String, u32> {
    statements
        .iter()
        .filter_map(|statement| match &statement.kind {
            StmtKind::FnDecl {
                name,
                visibility: Visibility::Public,
                ..
            } => Some((name.clone(), statement.line)),
            _ => None,
        })
        .collect()
}

/// A walk over one function's body.
struct Scan<'a> {
    found: Function,
    problems: &'a mut Vec<(u32, String)>,
}

impl Scan<'_> {
    fn statements(&mut self, statements: &[Stmt]) {
        for statement in statements {
            self.statement(statement);
        }
    }

    fn statement(&mut self, statement: &Stmt) {
        match &statement.kind {
            StmtKind::Let { value, .. } => self.expression(value),
            StmtKind::Assign { target, value, .. } => {
                match target {
                    AssignTarget::Variable(_) => {}
                    AssignTarget::Index { object, index } => {
                        self.expression(object);
                        self.expression(index);
                    }
                    AssignTarget::Field { object, .. } => self.expression(object),
                }
                self.expression(value);
            }
            StmtKind::If {
                condition,
                body,
                else_ifs,
                else_body,
            } => {
                self.expression(condition);
                self.statements(body);
                for (condition, body) in else_ifs {
                    self.expression(condition);
                    self.statements(body);
                }
                if let Some(body) = else_body {
                    self.statements(body);
                }
            }
            StmtKind::While { condition, body } => {
                self.expression(condition);
                self.statements(body);
            }
            StmtKind::Repeat { count, body } => {
                self.expression(count);
                self.statements(body);
            }
            StmtKind::ForIn { iterable, body, .. } => {
                self.expression(iterable);
                self.statements(body);
            }
            StmtKind::FnDecl { body, .. } | StmtKind::MethodDecl { body, .. } => {
                self.statements(body);
            }
            StmtKind::Return { value } => {
                if let Some(value) = value {
                    self.expression(value);
                }
            }
            StmtKind::ExprStmt(expression) => self.expression(expression),
            // An import inside a function would load at run time, where the
            // wiring could not see it.
            StmtKind::Use { .. } => self.problems.push((
                statement.line,
                "`use` belongs at the top level of the file, not inside a function or block"
                    .to_string(),
            )),
            StmtKind::Break
            | StmtKind::Continue
            | StmtKind::PublicSurface { .. }
            | StmtKind::StructDecl { .. }
            | StmtKind::EnumDecl { .. } => {}
        }
    }

    fn expression(&mut self, expression: &Expr) {
        match &expression.kind {
            ExprKind::Int(_)
            | ExprKind::Number(_)
            | ExprKind::Str(_)
            | ExprKind::StringInterp(_)
            | ExprKind::Bool(_)
            | ExprKind::None => {}
            ExprKind::Ident(name) => {
                self.found.mentions.insert(name.clone());
            }
            ExprKind::BinaryOp { left, right, .. } => {
                self.expression(left);
                self.expression(right);
            }
            ExprKind::UnaryOp { expr, .. } | ExprKind::Try(expr) => self.expression(expr),
            ExprKind::Call { callee, args } => {
                if let ExprKind::Ident(function) = &callee.kind {
                    // Where the event or ask name sits in the call.
                    let named = match function.as_str() {
                        "send" => Some((0, "event")),
                        "send_to" => Some((1, "event")),
                        "ask" => Some((1, "ask")),
                        _ => None,
                    };
                    if let Some((index, what)) = named
                        && let Some(name) = args.get(index)
                    {
                        match (&name.kind, what) {
                            (ExprKind::Str(name), "ask") => {
                                self.found.puts.insert(name.clone());
                            }
                            (ExprKind::Str(name), _) => {
                                self.found.sends.insert(name.clone());
                            }
                            _ => self.problems.push((
                                expression.line,
                                format!(
                                    "the {what} name given to `{function}` must be a string literal such as \"hit\", not a computed value: the engine reads each behaviour's wiring from its script"
                                ),
                            )),
                        }
                    }
                }
                self.expression(callee);
                for argument in args {
                    self.expression(argument);
                }
            }
            ExprKind::MethodCall {
                object,
                method,
                args,
            } => {
                self.found.mentions.insert(method.clone());
                self.expression(object);
                for argument in args {
                    self.expression(argument);
                }
            }
            ExprKind::FieldAccess { object, field } => {
                self.found.mentions.insert(field.clone());
                self.expression(object);
            }
            ExprKind::StructConstruct { fields, .. } => {
                for (_, value) in fields {
                    self.expression(value);
                }
            }
            ExprKind::EnumConstruct { payload, .. } => match payload {
                VariantPayload::Unit => {}
                VariantPayload::Tuple(values) => {
                    for value in values {
                        self.expression(value);
                    }
                }
                VariantPayload::Struct(fields) => {
                    for (_, value) in fields {
                        self.expression(value);
                    }
                }
            },
            ExprKind::Index { object, index } => {
                self.expression(object);
                self.expression(index);
            }
            ExprKind::Array(values) => {
                for value in values {
                    self.expression(value);
                }
            }
            ExprKind::Dict(entries) => {
                for (_, value) in entries {
                    self.expression(value);
                }
            }
            ExprKind::IfExpr {
                condition,
                then_expr,
                else_expr,
            } => {
                self.expression(condition);
                self.expression(then_expr);
                self.expression(else_expr);
            }
            ExprKind::Lambda { body, .. } => self.statements(body),
            ExprKind::Match { scrutinee, arms } => {
                self.expression(scrutinee);
                for arm in arms {
                    if let Some(guard) = &arm.guard {
                        self.expression(guard);
                    }
                    self.expression(&arm.body);
                }
            }
        }
    }
}

/// One behaviour's script together with the modules it imports.
pub(crate) struct Program<'a> {
    /// The game modules imported, directly or through another module.
    pub modules: BTreeSet<String>,
    functions: Vec<&'a Function>,
}

impl<'a> Program<'a> {
    pub fn new(own: &'a FileWiring, modules: &'a BTreeMap<String, ModuleDef>) -> Self {
        let mut imported = BTreeSet::new();
        let mut functions: Vec<&Function> = own.functions.iter().collect();
        let mut pending: Vec<&str> = own.uses.iter().map(|(path, _)| path.as_str()).collect();
        while let Some(name) = pending.pop() {
            let Some(module) = modules.get(name) else {
                continue;
            };
            if imported.insert(name.to_string()) {
                functions.extend(&module.wiring.functions);
                pending.extend(module.imports.iter().map(String::as_str));
            }
        }
        Self {
            modules: imported,
            functions,
        }
    }

    /// The events and asks the function called `name` may send and put,
    /// itself or through any function it may reach.
    pub fn reach(&self, name: &str) -> (BTreeSet<String>, BTreeSet<String>) {
        let mut sends = BTreeSet::new();
        let mut puts = BTreeSet::new();
        let mut seen = BTreeSet::new();
        let mut pending = vec![name, ""];
        while let Some(name) = pending.pop() {
            if !seen.insert(name) {
                continue;
            }
            for function in self.functions.iter().filter(|found| found.name == name) {
                sends.extend(function.sends.iter().cloned());
                puts.extend(function.puts.iter().cloned());
                pending.extend(function.mentions.iter().map(String::as_str));
            }
        }
        (sends, puts)
    }
}

/// Who handles and sends one event.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct EventWiring {
    pub handled_by: BTreeSet<String>,
    pub sent_by: BTreeSet<String>,
}

/// Who answers and puts one ask.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct AskWiring {
    pub answered_by: BTreeSet<String>,
    pub put_by: BTreeSet<String>,
}

/// One step round a cycle: `behaviour` handles `event` and may send the
/// next step's event. The last step sends the first step's event.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub struct WiringStep {
    pub event: String,
    pub behaviour: String,
}

/// A cycle in the event wiring: events that can cause each other without
/// end. It starts at its least step, so one cycle is always written the
/// same way.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub struct WiringCycle {
    pub steps: Vec<WiringStep>,
}

impl WiringCycle {
    /// The cycle as a sentence, for a report.
    pub(crate) fn describe(&self) -> String {
        let first = &self.steps[0].event;
        let events: Vec<&str> = self
            .steps
            .iter()
            .map(|step| step.event.as_str())
            .chain([first.as_str()])
            .collect();
        let senders: Vec<String> = self
            .steps
            .iter()
            .zip(&events[1..])
            .map(|(step, next)| {
                format!(
                    "`{}` handles `{}` and sends `{next}`",
                    step.behaviour, step.event
                )
            })
            .collect();
        format!(
            "cycle in the event wiring: {} ({}). Events going round it stop at max_event_chain",
            events.join(" -> "),
            senders.join("; ")
        )
    }
}

/// The wiring of every loaded behaviour, by event and by ask.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Wiring {
    /// Every declared event, and any other event a script names.
    pub events: BTreeMap<String, EventWiring>,
    /// Every declared ask, and any other ask a script names.
    pub asks: BTreeMap<String, AskWiring>,
    pub cycles: Vec<WiringCycle>,
}

impl World {
    /// Who handles and sends each event, who answers and puts each ask, and
    /// the cycles among the events. Each behaviour's own part of it is in
    /// its [`BehaviourDef`].
    pub fn wiring(&self) -> Wiring {
        let mut wiring = Wiring::default();
        for name in self.defs.events.keys() {
            wiring.events.entry(name.clone()).or_default();
        }
        for name in self.defs.asks.keys() {
            wiring.asks.entry(name.clone()).or_default();
        }
        for (name, behaviour) in &self.defs.behaviours {
            let Wiring { events, asks, .. } = &mut wiring;
            for handled in &behaviour.events {
                let event = events.entry(handled.clone()).or_default();
                event.handled_by.insert(name.clone());
            }
            for sent in behaviour.sends.values().flatten() {
                let event = events.entry(sent.clone()).or_default();
                event.sent_by.insert(name.clone());
            }
            for answered in &behaviour.answers {
                let ask = asks.entry(answered.clone()).or_default();
                ask.answered_by.insert(name.clone());
            }
            for put in &behaviour.puts {
                let ask = asks.entry(put.clone()).or_default();
                ask.put_by.insert(name.clone());
            }
        }
        wiring.cycles = cycles(&self.defs.behaviours).into_iter().collect();
        wiring
    }
}

/// The cycles in the event wiring: for every way one handler's event leads
/// to another, the shortest way back, if there is one. A change that makes
/// a cycle possible adds a send that lies on one, so it always adds a cycle
/// here.
pub(crate) fn cycles(behaviours: &BTreeMap<String, BehaviourDef>) -> BTreeSet<WiringCycle> {
    // Event to (behaviour that handles it, event that handler may send).
    let mut leads: BTreeMap<&str, Vec<(&str, &str)>> = BTreeMap::new();
    for (name, behaviour) in behaviours {
        for (handled, sent) in &behaviour.sends {
            let from = leads.entry(handled).or_default();
            from.extend(sent.iter().map(|sent| (name.as_str(), sent.as_str())));
        }
    }
    let mut found = BTreeSet::new();
    for (event, sends) in &leads {
        for (behaviour, sent) in sends {
            let Some(back) = way(&leads, sent, event) else {
                continue;
            };
            let mut steps = vec![(*event, *behaviour)];
            steps.extend(back);
            let least = (0..steps.len())
                .min_by_key(|index| steps[*index])
                .unwrap_or(0);
            steps.rotate_left(least);
            found.insert(WiringCycle {
                steps: steps
                    .into_iter()
                    .map(|(event, behaviour)| WiringStep {
                        event: event.to_string(),
                        behaviour: behaviour.to_string(),
                    })
                    .collect(),
            });
        }
    }
    found
}

/// The shortest run of steps that leads from the event `from` to the event
/// `to`: each step is (event, behaviour that handles it and sends the next).
fn way<'a>(
    leads: &BTreeMap<&'a str, Vec<(&'a str, &'a str)>>,
    from: &'a str,
    to: &str,
) -> Option<Vec<(&'a str, &'a str)>> {
    if from == to {
        return Some(Vec::new());
    }
    // Breadth first, remembering how each event was reached.
    let mut reached: BTreeMap<&str, (&str, &str)> = BTreeMap::new();
    let mut queue = VecDeque::from([from]);
    while let Some(event) = queue.pop_front() {
        for (behaviour, sent) in leads.get(event).map_or(&[][..], Vec::as_slice) {
            if *sent == to {
                let mut steps = vec![(event, *behaviour)];
                let mut at = event;
                while let Some((previous, behaviour)) = reached.get(at) {
                    steps.push((*previous, *behaviour));
                    at = previous;
                }
                steps.reverse();
                return Some(steps);
            }
            if *sent != from && !reached.contains_key(sent) {
                reached.insert(sent, (event, *behaviour));
                queue.push_back(sent);
            }
        }
    }
    None
}
