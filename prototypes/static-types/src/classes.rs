use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    rc::Rc,
};

use cafebabe::{
    ParseOptions,
    attributes::{Annotation, AnnotationElementValue, AttributeData, AttributeInfo},
    parse_class_with_options,
};

use crate::jars::{Jar, JavaRuntime};

#[derive(Clone, Debug, PartialEq)]
pub enum Type {
    Primitive(char),
    Class(String, Vec<Type>),
    Variable(String),
    Array(Box<Type>),
    Any,
}

#[derive(Clone, Debug, Default)]
pub struct TypeParameter {
    pub name: String,
    pub bound: Option<Type>,
}

#[derive(Clone, Debug)]
pub struct Field {
    pub name: String,
    pub ty: Type,
    pub is_static: bool,
    pub is_final: bool,
    pub is_enum_constant: bool,
    pub info: Option<String>,
}

#[derive(Clone, Debug)]
pub struct Method {
    pub name: String,
    pub descriptor: String,
    pub type_parameters: Vec<TypeParameter>,
    pub parameters: Vec<(String, Type)>,
    pub returns: Type,
    pub is_static: bool,
    pub is_abstract: bool,
    pub is_varargs: bool,
    pub info: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub struct Class {
    pub name: String,
    pub is_interface: bool,
    pub is_abstract: bool,
    pub is_enum: bool,
    pub type_parameters: Vec<TypeParameter>,
    pub superclass: Option<Type>,
    pub interfaces: Vec<Type>,
    pub fields: Vec<Field>,
    pub methods: Vec<Method>,
}

struct Signature<'a> {
    text: &'a [u8],
    at: usize,
}

impl<'a> Signature<'a> {
    fn new(text: &'a str) -> Self {
        Self {
            text: text.as_bytes(),
            at: 0,
        }
    }

    fn peek(&self) -> u8 {
        self.text.get(self.at).copied().unwrap_or(0)
    }

    fn eat(&mut self, byte: u8) -> bool {
        let found = self.peek() == byte;
        self.at += found as usize;
        found
    }

    fn until(&mut self, stops: &[u8]) -> String {
        let start = self.at;
        while self.at < self.text.len() && !stops.contains(&self.text[self.at]) {
            self.at += 1;
        }
        String::from_utf8_lossy(&self.text[start..self.at]).into_owned()
    }

    fn type_parameters(&mut self) -> Vec<TypeParameter> {
        let mut parameters = Vec::new();
        if self.eat(b'<') {
            while !self.eat(b'>') {
                let name = self.until(b":");
                let mut bound = None;
                while self.eat(b':') {
                    if self.peek() != b':' {
                        bound = bound.or(Some(self.ty()));
                    }
                }
                parameters.push(TypeParameter { name, bound });
            }
        }
        parameters
    }

    fn ty(&mut self) -> Type {
        let kind = self.peek();
        self.at += 1;
        match kind {
            b'[' => Type::Array(Box::new(self.ty())),
            b'T' => {
                let name = self.until(b";");
                self.at += 1;
                Type::Variable(name)
            }
            b'L' => {
                let mut name = self.until(b"<;.");
                let mut arguments = self.type_arguments();
                while self.eat(b'.') {
                    name = format!("{name}${}", self.until(b"<;."));
                    arguments = self.type_arguments();
                }
                self.at += 1;
                Type::Class(name, arguments)
            }
            0 => Type::Any,
            primitive => Type::Primitive(primitive as char),
        }
    }

    fn type_arguments(&mut self) -> Vec<Type> {
        let mut arguments = Vec::new();
        if self.eat(b'<') {
            while !self.eat(b'>') {
                if self.eat(b'*') {
                    arguments.push(Type::Any);
                } else {
                    let _ = self.eat(b'+') || self.eat(b'-');
                    arguments.push(self.ty());
                }
            }
        }
        arguments
    }

    fn parameters(&mut self) -> Vec<Type> {
        let mut parameters = Vec::new();
        if self.eat(b'(') {
            while !self.eat(b')') {
                parameters.push(self.ty());
            }
        }
        parameters
    }
}

pub fn parse_type(descriptor: &str) -> Type {
    Signature::new(descriptor).ty()
}

pub fn annotations<'a, 'b>(
    attributes: &'b [AttributeInfo<'a>],
) -> impl Iterator<Item = (String, &'b Annotation<'a>)> {
    attributes
        .iter()
        .filter_map(|attribute| match &attribute.data {
            AttributeData::RuntimeVisibleAnnotations(list)
            | AttributeData::RuntimeInvisibleAnnotations(list) => Some(list),
            _ => None,
        })
        .flatten()
        .map(|annotation| {
            let name = annotation.type_descriptor.to_string();
            let name = name.trim_end_matches(';');
            (
                name.rsplit('/').next().unwrap_or(name).to_owned(),
                annotation,
            )
        })
}

pub fn annotation_text(annotation: &Annotation, element: &str) -> Option<String> {
    annotation
        .elements
        .iter()
        .find(|candidate| candidate.name == element)
        .and_then(|candidate| match &candidate.value {
            AnnotationElementValue::StringConstant(text) => Some(text.to_string()),
            _ => None,
        })
}

fn signature<'b>(attributes: &'b [AttributeInfo]) -> Option<&'b str> {
    attributes
        .iter()
        .find_map(|attribute| match &attribute.data {
            AttributeData::Signature(text) => Some(text.as_ref()),
            _ => None,
        })
}

/// JavaScript name of a member, or `None` when KubeJS hides it.
pub fn script_name(name: &str, attributes: &[AttributeInfo]) -> Option<String> {
    let mut result = name.strip_prefix("kjs$").unwrap_or(name).to_owned();
    for (annotation, content) in annotations(attributes) {
        match annotation.as_str() {
            "HideFromJS" => return None,
            "RemapForJS" => result = annotation_text(content, "value").unwrap_or(result),
            _ => {}
        }
    }
    Some(result)
}

fn info(attributes: &[AttributeInfo]) -> Option<String> {
    annotations(attributes)
        .find(|(name, _)| name == "Info")
        .and_then(|(_, annotation)| annotation_text(annotation, "value"))
        .filter(|text| !text.is_empty())
}

fn parameter_names(attributes: &[AttributeInfo], types: &[Type], is_static: bool) -> Vec<String> {
    let mut names: Vec<Option<String>> = vec![None; types.len()];
    for attribute in attributes {
        match &attribute.data {
            AttributeData::MethodParameters(list) if list.len() == types.len() => {
                for (name, entry) in names.iter_mut().zip(list) {
                    *name = entry.name.as_ref().map(|text| text.to_string());
                }
            }
            AttributeData::Code(code) => {
                let mut slot = !is_static as u16;
                let slots: Vec<u16> = types
                    .iter()
                    .map(|ty| {
                        let current = slot;
                        slot += 1 + matches!(ty, Type::Primitive('J' | 'D')) as u16;
                        current
                    })
                    .collect();
                for inner in &code.attributes {
                    if let AttributeData::LocalVariableTable(variables) = &inner.data {
                        for variable in variables.iter().filter(|variable| variable.start_pc == 0) {
                            if let Some(at) = slots.iter().position(|slot| *slot == variable.index)
                            {
                                names[at] = Some(variable.name.to_string());
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }
    names
        .into_iter()
        .enumerate()
        .map(|(index, name)| name.unwrap_or_else(|| format!("arg{index}")))
        .collect()
}

fn parse(data: &[u8]) -> Option<Class> {
    use cafebabe::{ClassAccessFlags as C, FieldAccessFlags as F, MethodAccessFlags as M};

    let mut options = ParseOptions::default();
    options.parse_bytecode(false);
    let file = parse_class_with_options(data, &options).ok()?;

    let mut class = Class {
        name: file.this_class.to_string(),
        is_interface: file.access_flags.contains(C::INTERFACE),
        is_abstract: file.access_flags.contains(C::ABSTRACT),
        is_enum: file.access_flags.contains(C::ENUM),
        ..Class::default()
    };
    if let Some(text) = signature(&file.attributes) {
        let mut reader = Signature::new(text);
        class.type_parameters = reader.type_parameters();
        class.superclass = Some(reader.ty());
        while reader.peek() != 0 {
            class.interfaces.push(reader.ty());
        }
    } else {
        class.superclass = file
            .super_class
            .as_ref()
            .map(|name| Type::Class(name.to_string(), Vec::new()));
        class.interfaces = file
            .interfaces
            .iter()
            .map(|name| Type::Class(name.to_string(), Vec::new()))
            .collect();
    }

    for field in &file.fields {
        if !field.access_flags.contains(F::PUBLIC) || field.access_flags.contains(F::SYNTHETIC) {
            continue;
        }
        let Some(name) = script_name(&field.name, &field.attributes) else {
            continue;
        };
        let descriptor = field.descriptor.to_string();
        class.fields.push(Field {
            name,
            ty: parse_type(signature(&field.attributes).unwrap_or(&descriptor)),
            is_static: field.access_flags.contains(F::STATIC),
            is_final: field.access_flags.contains(F::FINAL),
            is_enum_constant: field.access_flags.contains(F::ENUM),
            info: info(&field.attributes),
        });
    }

    for method in &file.methods {
        let flags = method.access_flags;
        if !flags.contains(M::PUBLIC)
            || flags.intersects(M::SYNTHETIC | M::BRIDGE)
            || method.name == "<clinit>"
        {
            continue;
        }
        let Some(name) = script_name(&method.name, &method.attributes) else {
            continue;
        };
        let descriptor = method.descriptor.to_string();
        let is_static = flags.contains(M::STATIC);
        let erased = Signature::new(&descriptor).parameters();
        let mut reader = Signature::new(signature(&method.attributes).unwrap_or(&descriptor));
        let mut type_parameters = reader.type_parameters();
        let mut types = reader.parameters();
        let mut returns = reader.ty();
        // Generic signatures leave out compiler-added parameters (enums, inner classes).
        if types.len() != erased.len() {
            let mut reader = Signature::new(&descriptor);
            type_parameters.clear();
            types = reader.parameters();
            returns = reader.ty();
        }
        let names = parameter_names(&method.attributes, &erased, is_static);
        class.methods.push(Method {
            name,
            descriptor,
            type_parameters,
            parameters: names.into_iter().zip(types).collect(),
            returns,
            is_static,
            is_abstract: flags.contains(M::ABSTRACT),
            is_varargs: flags.contains(M::VARARGS),
            info: info(&method.attributes),
        });
    }
    Some(class)
}

/// What a mixin changes on its target, as seen from scripts.
#[derive(Default)]
pub struct Patch {
    pub interfaces: Vec<Type>,
    pub hidden: HashSet<(String, String)>,
    pub renamed: HashMap<(String, String), String>,
}

pub struct Classes<'a> {
    jars: &'a [Jar],
    runtime: &'a JavaRuntime,
    index: HashMap<&'a str, usize>,
    pub patches: HashMap<String, Patch>,
    cache: RefCell<HashMap<String, Option<Rc<Class>>>>,
}

impl<'a> Classes<'a> {
    pub fn new(jars: &'a [Jar], runtime: &'a JavaRuntime) -> Self {
        let mut index = HashMap::new();
        for (at, jar) in jars.iter().enumerate() {
            for entry in &jar.entries {
                if let Some(name) = entry.strip_suffix(".class") {
                    index.entry(name).or_insert(at);
                }
            }
        }
        Self {
            jars,
            runtime,
            index,
            patches: HashMap::new(),
            cache: RefCell::default(),
        }
    }

    pub fn known(&self) -> usize {
        self.index.len()
    }

    pub fn bytes(&self, name: &str) -> Option<Vec<u8>> {
        match self.index.get(name) {
            Some(jar) => self.jars[*jar].read(&format!("{name}.class")),
            None => self.runtime.read(name),
        }
    }

    pub fn get(&self, name: &str) -> Option<Rc<Class>> {
        if let Some(class) = self.cache.borrow().get(name) {
            return class.clone();
        }
        let class = self
            .bytes(name)
            .and_then(|data| parse(&data))
            .map(|mut class| {
                if let Some(patch) = self.patches.get(name) {
                    let key = |method: &Method| (method.name.clone(), method.descriptor.clone());
                    class
                        .methods
                        .retain(|method| !patch.hidden.contains(&key(method)));
                    for method in &mut class.methods {
                        if let Some(name) = patch.renamed.get(&key(method)) {
                            method.name = name.clone();
                        }
                    }
                    for field in &mut class.fields {
                        let key = (field.name.clone(), String::new());
                        if let Some(name) = patch.renamed.get(&key) {
                            field.name = name.clone();
                        }
                    }
                    class.interfaces.extend(patch.interfaces.iter().cloned());
                }
                Rc::new(class)
            });
        self.cache
            .borrow_mut()
            .insert(name.to_owned(), class.clone());
        class
    }

    pub fn is_subclass(&self, name: &str, ancestor: &str) -> bool {
        name == ancestor
            || self.get(name).is_some_and(|class| {
                matches!(&class.superclass, Some(Type::Class(parent, _)) if self.is_subclass(parent, ancestor))
            })
    }
}

/// Reads a dotted class name such as `a.b.C$D`.
pub fn internal_name(name: &str) -> String {
    name.replace('.', "/")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_generic_signatures() {
        let mut reader = Signature::new("<T:La/B;>(Ljava/util/Map<TT;+La/B$C;>;[I)V");
        let parameters = reader.type_parameters();
        assert_eq!(parameters[0].name, "T");
        let expected = Type::Class(
            "java/util/Map".into(),
            vec![
                Type::Variable("T".into()),
                Type::Class("a/B$C".into(), Vec::new()),
            ],
        );
        let types = reader.parameters();
        assert_eq!(types[0], expected);
        assert_eq!(types[1], Type::Array(Box::new(Type::Primitive('I'))));
        assert_eq!(reader.ty(), Type::Primitive('V'));
    }
}
