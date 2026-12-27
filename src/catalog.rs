//! What policies can speak of: the actions, components and facts that exist. A policy that names
//! another is a typing mistake, and is refused when it is saved.

use telegraph::access::Statement;

/// The component that owns a resource names its actions. signalbox checks those that change what is
/// declared, and the owner checks the others.
const ACTIONS: [&str; 37] = [
    "pointsman:SendEvent",
    "pointsman:PutSubscription",
    "pointsman:DeleteSubscription",
    "pointsman:ReadSubscription",
    "roundhouse:CallFunction",
    "roundhouse:PutFunction",
    "roundhouse:DeleteFunction",
    "roundhouse:ReadFunction",
    "stationmaster:PutTenant",
    "stationmaster:ReadTenant",
    "stationmaster:DeleteTenant",
    "stationmaster:PutUser",
    "stationmaster:ReadUser",
    "stationmaster:DeleteUser",
    "stationmaster:PutGroup",
    "stationmaster:ReadGroup",
    "stationmaster:DeleteGroup",
    "stationmaster:PutRole",
    "stationmaster:ReadRole",
    "stationmaster:DeleteRole",
    "stationmaster:PutPolicy",
    "stationmaster:ReadPolicy",
    "stationmaster:DeletePolicy",
    "stationmaster:PutAccount",
    "stationmaster:ReadAccount",
    "stationmaster:DeleteAccount",
    "stationmaster:PutLimit",
    "stationmaster:ReadLimit",
    "stationmaster:DeleteLimit",
    "stationmaster:PutComponent",
    "stationmaster:ReadComponent",
    "stationmaster:DeleteComponent",
    "stationmaster:AcceptComponent",
    "stationmaster:ReadChanges",
    "stationmaster:Explain",
    "stationmaster:AssumeRole",
    "stationmaster:PassRole",
];

const COMPONENTS: [&str; 3] = ["pointsman", "roundhouse", "stationmaster"];

/// The components that connect here, each with the kind of what it signs for.
const CONNECTED: [(&str, &str); 2] = [("pointsman", "destination"), ("roundhouse", "function")];

const FACTS: [&str; 3] = ["event.source", "event.type", "http.method"];

/// Whether everything that a statement names exists. A pattern has to fit something.
pub fn check(statement: &Statement) -> Result<(), String> {
    for action in &statement.actions {
        check_action(action)?;
    }
    for resource in &statement.resources {
        check_resource(resource)?;
    }
    for fact in statement.conditions.keys() {
        check_fact(fact)?;
    }
    Ok(())
}

pub fn check_action(action: &str) -> Result<(), String> {
    if ACTIONS.iter().any(|known| fits(action, known)) {
        Ok(())
    } else {
        Err(format!("there is no action `{action}`"))
    }
}

pub fn check_resource(resource: &str) -> Result<(), String> {
    let component = resource.split(':').next().unwrap_or_default();
    if COMPONENTS.iter().any(|known| fits(component, known)) {
        Ok(())
    } else {
        Err(format!("`{resource}`: there is no component `{component}`"))
    }
}

pub fn check_fact(fact: &str) -> Result<(), String> {
    if FACTS.contains(&fact) {
        Ok(())
    } else {
        let known = FACTS.join(", ");
        Err(format!("there is no condition `{fact}`; there are {known}"))
    }
}

/// What a component signs for, besides itself.
pub fn signs_for(component: &str) -> Result<&'static str, String> {
    let found = CONNECTED.iter().find(|(known, _)| *known == component);
    let (_, kind) = found.ok_or_else(|| {
        let known: Vec<_> = CONNECTED.iter().map(|(known, _)| *known).collect();
        let known = known.join(", ");
        format!("`{component}` is not a component that connects; there are {known}")
    })?;
    Ok(kind)
}

/// `*` stands for any characters.
pub fn fits(pattern: &str, text: &str) -> bool {
    match pattern.split_once('*') {
        None => pattern == text,
        Some((start, rest)) => text.strip_prefix(start).is_some_and(|text| {
            let mut ends = text.char_indices().map(|(at, _)| at).chain([text.len()]);
            ends.any(|end| fits(rest, &text[end..]))
        }),
    }
}
