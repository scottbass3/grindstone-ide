//! What KubeJS plugins declare in code, read from their bytecode.

use std::collections::HashSet;

use cafebabe::{
    ClassFile,
    attributes::{AnnotationElementValue, AttributeData, BootstrapMethodEntry, CodeData},
    bytecode::Opcode,
    constant_pool::{BootstrapArgument, InvokeDynamic, LiteralConstant, Loadable, MemberRef},
    parse_class,
};
use serde_json::Value;

use crate::{
    classes::{Classes, Type, annotation_text, annotations, internal_name, parse_type},
    jars::Jar,
};

const KUBEJS: &str = "dev/latvian/mods/kubejs/";

#[derive(Clone, Debug)]
pub enum Binding {
    Class(String),
    Value(Type),
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Side {
    Server,
    Client,
    Startup,
    Common,
}

#[derive(Clone, Debug)]
pub enum Target {
    Registry(String),
    AnyRegistry,
    Class(String),
    Text,
}

#[derive(Debug)]
pub struct Event {
    pub name: String,
    pub side: Side,
    pub class: String,
    pub target: Option<Target>,
    pub target_required: bool,
}

#[derive(Debug)]
pub struct EventGroup {
    pub name: String,
    pub events: Vec<Event>,
}

#[derive(Default)]
pub struct Plugins {
    pub bindings: Vec<(String, Binding)>,
    pub groups: Vec<EventGroup>,
    /// Classes KubeJS builds from plain script values.
    pub converted: HashSet<String>,
}

fn code<'a, 'b>(file: &'b ClassFile<'a>, method: &str) -> Option<&'b CodeData<'a>> {
    file.methods
        .iter()
        .filter(|candidate| candidate.name == method)
        .flat_map(|candidate| &candidate.attributes)
        .find_map(|attribute| match &attribute.data {
            AttributeData::Code(code) => Some(code),
            _ => None,
        })
}

fn opcodes<'a, 'b>(
    file: &'b ClassFile<'a>,
    method: &str,
) -> impl Iterator<Item = &'b Opcode<'a>> + use<'a, 'b> {
    code(file, method)
        .and_then(|code| code.bytecode.as_ref())
        .into_iter()
        .flat_map(|bytecode| bytecode.opcodes.iter().map(|(_, opcode)| opcode))
}

fn called<'a, 'b>(opcode: &'b Opcode<'a>) -> Option<&'b MemberRef<'a>> {
    match opcode {
        Opcode::Invokevirtual(member)
        | Opcode::Invokestatic(member)
        | Opcode::Invokespecial(member)
        | Opcode::Invokeinterface(member, _) => Some(member),
        _ => None,
    }
}

fn return_type(descriptor: &str) -> Type {
    parse_type(descriptor.rsplit(')').next().unwrap_or("V"))
}

/// Class returned by a `() -> Some.class` lambda.
fn supplied_class(file: &ClassFile, call: &InvokeDynamic) -> Option<String> {
    let entries: &Vec<BootstrapMethodEntry> =
        file.attributes
            .iter()
            .find_map(|attribute| match &attribute.data {
                AttributeData::BootstrapMethods(entries) => Some(entries),
                _ => None,
            })?;
    let handle = entries
        .get(call.attr_index as usize)?
        .arguments
        .iter()
        .find_map(|argument| match argument {
            BootstrapArgument::MethodHandle(handle) => Some(handle),
            _ => None,
        })?;
    opcodes(file, &handle.member_ref.name).find_map(|opcode| match opcode {
        Opcode::Ldc(Loadable::ClassInfo(name)) | Opcode::LdcW(Loadable::ClassInfo(name)) => {
            Some(name.to_string())
        }
        _ => None,
    })
}

fn registry_of_field(field: &str) -> String {
    field.to_ascii_lowercase()
}

/// Follows an `EventTargetType` constant to the statement that creates it.
fn target(classes: &Classes, field: &MemberRef) -> Target {
    let name = field.name_and_type.name.as_ref();
    if field.class_name.ends_with("/EventTargetType") {
        return match name {
            "REGISTRY" => Target::AnyRegistry,
            _ => Target::Text,
        };
    }
    let Some(data) = classes.bytes(&field.class_name) else {
        return Target::Text;
    };
    let Ok(file) = parse_class(&data) else {
        return Target::Text;
    };
    let mut found = Target::Text;
    for opcode in opcodes(&file, "<clinit>") {
        match opcode {
            Opcode::Getstatic(member) if member.class_name.ends_with("/Registries") => {
                found = Target::Registry(registry_of_field(&member.name_and_type.name));
            }
            Opcode::Ldc(Loadable::ClassInfo(class)) | Opcode::LdcW(Loadable::ClassInfo(class))
                if !matches!(found, Target::Registry(_)) =>
            {
                found = Target::Class(class.to_string());
            }
            Opcode::Putstatic(member) => {
                if member.name_and_type.name == name {
                    return found;
                }
                found = Target::Text;
            }
            _ => {}
        }
    }
    Target::Text
}

fn event_group(classes: &Classes, owner: &str) -> Option<EventGroup> {
    let data = classes.bytes(owner)?;
    let file = parse_class(&data).ok()?;
    let mut group = EventGroup {
        name: String::new(),
        events: Vec::new(),
    };
    let mut text = String::new();
    let mut class = None;
    let mut field: Option<&MemberRef> = None;
    for opcode in opcodes(&file, "<clinit>") {
        match opcode {
            Opcode::Ldc(Loadable::LiteralConstant(LiteralConstant::String(value)))
            | Opcode::LdcW(Loadable::LiteralConstant(LiteralConstant::String(value))) => {
                text = value.to_string();
            }
            Opcode::Invokedynamic(call) => {
                class = supplied_class(&file, call).or(class);
            }
            Opcode::Getstatic(member) => field = Some(member),
            _ => {}
        }
        let Some(member) = called(opcode) else {
            continue;
        };
        let method = member.name_and_type.name.as_ref();
        if member.class_name.ends_with("/EventGroup") {
            let side = match method {
                "of" => {
                    group.name = text.clone();
                    continue;
                }
                "server" => Side::Server,
                "client" => Side::Client,
                "startup" => Side::Startup,
                _ => Side::Common,
            };
            if let Some(class) = class.take() {
                group.events.push(Event {
                    name: text.clone(),
                    side,
                    class,
                    target: None,
                    target_required: false,
                });
            }
        } else if matches!(method, "requiredTarget" | "supportsTarget")
            && let (Some(event), Some(field)) = (group.events.last_mut(), field)
        {
            event.target = Some(target(classes, field));
            event.target_required = method == "requiredTarget";
        }
    }
    (!group.name.is_empty()).then_some(group)
}

fn bindings(file: &ClassFile, found: &mut Vec<(String, Binding)>) {
    let mut name: Option<String> = None;
    let mut value = None;
    for opcode in opcodes(file, "registerBindings") {
        match opcode {
            Opcode::Ldc(constant) | Opcode::LdcW(constant) | Opcode::Ldc2W(constant) => {
                value = match constant {
                    Loadable::LiteralConstant(LiteralConstant::String(text)) if name.is_none() => {
                        name = Some(text.to_string());
                        None
                    }
                    Loadable::LiteralConstant(LiteralConstant::String(_)) => {
                        Some(Binding::Value(parse_type("Ljava/lang/String;")))
                    }
                    Loadable::ClassInfo(class) => Some(Binding::Class(class.to_string())),
                    _ => Some(Binding::Value(Type::Primitive('D'))),
                };
            }
            Opcode::Getstatic(member) | Opcode::Getfield(member) => {
                value = Some(Binding::Value(parse_type(&member.name_and_type.descriptor)));
            }
            _ => {}
        }
        let Some(member) = called(opcode) else {
            continue;
        };
        let method = member.name_and_type.name.as_ref();
        if member.class_name.ends_with("/BindingRegistry") && method == "add" {
            if let Some(name) = name.take() {
                found.push((name, value.take().unwrap_or(Binding::Value(Type::Any))));
            }
            value = None;
        } else if method == "<init>" {
            let class = Type::Class(member.class_name.to_string(), Vec::new());
            value = Some(Binding::Value(class));
        } else if !matches!(method, "valueOf" | "type") {
            value = Some(Binding::Value(return_type(
                &member.name_and_type.descriptor,
            )));
        }
    }
}

fn plugin_classes(jar: &Jar) -> Vec<String> {
    jar.read_text("kubejs.plugins.txt")
        .unwrap_or_default()
        .lines()
        .filter_map(|line| line.split('#').next()?.split_whitespace().next())
        .map(internal_name)
        .collect()
}

pub fn read_plugins(classes: &Classes, jars: &[Jar]) -> Plugins {
    let mut plugins = Plugins::default();
    for name in jars.iter().flat_map(plugin_classes) {
        let Some(data) = classes.bytes(&name) else {
            continue;
        };
        let Ok(file) = parse_class(&data) else {
            continue;
        };
        bindings(&file, &mut plugins.bindings);
        for opcode in opcodes(&file, "registerTypeWrappers") {
            if let Opcode::Ldc(Loadable::ClassInfo(class))
            | Opcode::LdcW(Loadable::ClassInfo(class)) = opcode
            {
                plugins.converted.insert(class.to_string());
            }
        }
        for opcode in opcodes(&file, "registerEvents") {
            if let Opcode::Getstatic(member) = opcode
                && member.name_and_type.descriptor == format!("L{KUBEJS}event/EventGroup;")
                && let Some(group) = event_group(classes, &member.class_name)
                && !plugins.groups.iter().any(|known| known.name == group.name)
            {
                plugins.groups.push(group);
            }
        }
    }
    plugins
}

/// Mixins of the mods that ship a KubeJS plugin.
pub fn apply_mixins(classes: &mut Classes, jars: &[Jar]) {
    for jar in jars {
        if !jar
            .entries
            .iter()
            .any(|entry| entry == "kubejs.plugins.txt")
        {
            continue;
        }
        let configs = jar
            .entries
            .iter()
            .filter(|entry| !entry.contains('/') && entry.ends_with(".mixins.json"));
        for config in configs {
            let Some(config) = jar
                .read_text(config)
                .and_then(|text| serde_json::from_str::<Value>(&text).ok())
            else {
                continue;
            };
            let package = internal_name(config["package"].as_str().unwrap_or_default());
            let names = ["mixins", "client"]
                .into_iter()
                .filter_map(|list| config[list].as_array())
                .flatten()
                .filter_map(Value::as_str);
            for name in names {
                let class = format!("{package}/{}", internal_name(name));
                if let Some(data) = jar.read(&format!("{class}.class")) {
                    apply_mixin(classes, &data);
                }
            }
        }
    }
}

fn apply_mixin(classes: &mut Classes, data: &[u8]) {
    let Ok(file) = parse_class(data) else {
        return;
    };
    let mut targets = Vec::new();
    for (name, annotation) in annotations(&file.attributes) {
        if name != "Mixin" {
            continue;
        }
        for element in &annotation.elements {
            if let AnnotationElementValue::ArrayValue(values) = &element.value {
                targets.extend(values.iter().filter_map(|value| match value {
                    AnnotationElementValue::ClassLiteral { class_name } => {
                        match parse_type(class_name) {
                            Type::Class(name, _) => Some(name),
                            _ => None,
                        }
                    }
                    AnnotationElementValue::StringConstant(name) => Some(internal_name(name)),
                    _ => None,
                }));
            }
        }
    }
    for target in targets {
        let patch = classes.patches.entry(target).or_default();
        patch.interfaces.extend(
            file.interfaces
                .iter()
                .map(|name| Type::Class(name.to_string(), Vec::new())),
        );
        let methods = file
            .methods
            .iter()
            .map(|m| (m.name.to_string(), m.descriptor.to_string(), &m.attributes));
        let fields = file
            .fields
            .iter()
            .map(|f| (f.name.to_string(), String::new(), &f.attributes));
        for (name, descriptor, attributes) in methods.chain(fields) {
            for (annotation, content) in annotations(attributes) {
                let key = (name.clone(), descriptor.clone());
                match annotation.as_str() {
                    "HideFromJS" => {
                        patch.hidden.insert(key);
                    }
                    "RemapForJS" => {
                        if let Some(new) = annotation_text(content, "value") {
                            patch.renamed.insert(key, new);
                        }
                    }
                    _ => {}
                }
            }
        }
    }
}
