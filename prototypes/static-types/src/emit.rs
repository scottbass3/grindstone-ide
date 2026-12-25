use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque},
    fmt::Write as _,
    fs,
    path::Path,
    rc::Rc,
};

use anyhow::Result;
use serde_json::Value;

use crate::{
    classes::{Class, Classes, Method, Type},
    data::{Data, RecipeKey, recipe_schema},
    kube::{Binding, Event, Plugins, Side, Target},
};

const ITEM_STACK: &str = "net/minecraft/world/item/ItemStack";
const INGREDIENT: &str = "net/minecraft/world/item/crafting/Ingredient";
const SIZED_INGREDIENT: &str = "net/neoforged/neoforge/common/crafting/SizedIngredient";
const FLUID_STACK: &str = "net/neoforged/neoforge/fluids/FluidStack";
const FLUID_INGREDIENT: &str = "net/neoforged/neoforge/fluids/crafting/FluidIngredient";
const SIZED_FLUID_INGREDIENT: &str = "net/neoforged/neoforge/fluids/crafting/SizedFluidIngredient";
const RECIPE_FILTER: &str = "dev/latvian/mods/kubejs/recipe/filter/RecipeFilter";
const RECIPES_EVENT: &str = "dev/latvian/mods/kubejs/recipe/RecipesKubeEvent";
const KUBE_RECIPE: &str = "dev/latvian/mods/kubejs/recipe/KubeRecipe";
const JAVA_WRAPPER: &str = "dev/latvian/mods/kubejs/plugin/builtin/wrapper/JavaWrapper";
const RHINO_CONTEXT: &str = "dev/latvian/mods/rhino/Context";
const COMPONENT: &str = "net/minecraft/network/chat/Component";

pub const INPUT_CLASSES: &[&str] = &[
    ITEM_STACK,
    INGREDIENT,
    SIZED_INGREDIENT,
    FLUID_STACK,
    FLUID_INGREDIENT,
    SIZED_FLUID_INGREDIENT,
    RECIPE_FILTER,
    KUBE_RECIPE,
    COMPONENT,
];

/// Short names KubeJS adds next to `event.recipes`.
const SHORTCUTS: &[(&str, &str)] = &[
    ("shaped", "kubejs:shaped"),
    ("shapeless", "kubejs:shapeless"),
    ("smelting", "minecraft:smelting"),
    ("blasting", "minecraft:blasting"),
    ("smoking", "minecraft:smoking"),
    ("campfireCooking", "minecraft:campfire_cooking"),
    ("stonecutting", "minecraft:stonecutting"),
    ("smithing", "minecraft:smithing_transform"),
    ("smithingTrim", "minecraft:smithing_trim"),
];

const RESERVED: &[&str] = &[
    "arguments",
    "await",
    "break",
    "case",
    "catch",
    "class",
    "const",
    "continue",
    "debugger",
    "default",
    "delete",
    "do",
    "else",
    "enum",
    "eval",
    "export",
    "extends",
    "false",
    "finally",
    "for",
    "function",
    "if",
    "implements",
    "import",
    "in",
    "instanceof",
    "interface",
    "let",
    "new",
    "null",
    "package",
    "private",
    "protected",
    "public",
    "return",
    "static",
    "super",
    "switch",
    "this",
    "throw",
    "true",
    "try",
    "typeof",
    "var",
    "void",
    "while",
    "with",
    "yield",
];

const JS_GLOBALS: &[&str] = &["JSON", "Math", "Date", "Map", "Set", "Object", "Array"];

/// Names visible from one generated module.
struct Module {
    package: Option<String>,
    imports: BTreeMap<String, BTreeMap<String, String>>,
    taken: HashSet<String>,
}

impl Module {
    /// Global files name their imports with type aliases, inside a namespace.
    fn aliases(&self) -> String {
        let mut out = String::new();
        for (package, symbols) in &self.imports {
            for (symbol, alias) in symbols {
                let _ = writeln!(
                    out,
                    "  type {alias} = import(\"@package/{package}\").{symbol};"
                );
            }
        }
        out
    }

    fn global() -> Self {
        Self {
            package: None,
            imports: BTreeMap::new(),
            taken: HashSet::new(),
        }
    }

    fn name(&mut self, class: &str, suffix: &str) -> String {
        let (package, simple) = split(class);
        let symbol = format!("${simple}{suffix}");
        match &self.package {
            Some(own) if own == package => symbol,
            _ => {
                let names = self.imports.entry(package.to_owned()).or_default();
                if let Some(alias) = names.get(&symbol) {
                    return alias.clone();
                }
                let mut alias = symbol.clone();
                let mut count = 0;
                while !self.taken.insert(alias.clone()) {
                    count += 1;
                    alias = format!("{symbol}${count}");
                }
                names.insert(symbol, alias.clone());
                alias
            }
        }
    }
}

/// Direct reference to a class, for files that cannot import it.
fn import(class: &str, symbol: &str) -> String {
    format!("import(\"@package/{}\").{symbol}", split(class).0)
}

fn split(class: &str) -> (&str, &str) {
    class.rsplit_once('/').unwrap_or(("", class))
}

fn property(name: &str) -> String {
    let plain = !name.is_empty()
        && !name.starts_with(|c: char| c.is_ascii_digit())
        && name
            .chars()
            .all(|c| c.is_alphanumeric() || c == '_' || c == '$');
    if plain {
        name.to_owned()
    } else {
        format!("{name:?}")
    }
}

fn parameter(name: &str) -> String {
    if RESERVED.contains(&name) {
        format!("{name}_")
    } else {
        property(name)
    }
}

fn group(ty: &str) -> String {
    if ty.contains('|') || ty.contains("=>") || ty.contains('&') {
        format!("({ty})")
    } else {
        ty.to_owned()
    }
}

fn camel_case(id: &str) -> String {
    let mut result = String::new();
    let mut upper = false;
    for c in id.chars() {
        if c.is_alphanumeric() {
            result.push(if upper { c.to_ascii_uppercase() } else { c });
            upper = false;
        } else {
            upper = true;
        }
    }
    result
}

pub fn registry_type(registry: &str) -> String {
    let name = registry.rsplit('/').next().unwrap_or(registry);
    let mut name = camel_case(name);
    name[..1].make_ascii_uppercase();
    name
}

fn substitute(ty: &Type, values: &HashMap<String, Type>) -> Type {
    match ty {
        Type::Variable(name) => values.get(name).cloned().unwrap_or_else(|| ty.clone()),
        Type::Array(inner) => Type::Array(Box::new(substitute(inner, values))),
        Type::Class(name, arguments) => Type::Class(
            name.clone(),
            arguments
                .iter()
                .map(|argument| substitute(argument, values))
                .collect(),
        ),
        other => other.clone(),
    }
}

fn type_arguments(class: &Class, arguments: &[Type]) -> HashMap<String, Type> {
    class
        .type_parameters
        .iter()
        .enumerate()
        .map(|(index, parameter)| {
            let value = arguments.get(index).cloned().unwrap_or(Type::Any);
            (parameter.name.clone(), value)
        })
        .collect()
}

fn overload_key(method: &Method) -> (&str, bool, &str) {
    let parameters = method.descriptor.split(')').next().unwrap_or_default();
    (&method.name, method.is_static, parameters)
}

fn bean(method: &Method) -> Option<(bool, String)> {
    let (setter, rest) = match (&method.name, method.parameters.len()) {
        (name, 0) if name.starts_with("get") => (false, &name[3..]),
        (name, 0) if name.starts_with("is") && method.returns == Type::Primitive('Z') => {
            (false, &name[2..])
        }
        (name, 1) if name.starts_with("set") => (true, &name[3..]),
        _ => return None,
    };
    let mut chars = rest.chars();
    let first = chars.next().filter(|c| c.is_ascii_uppercase())?;
    let name = match chars.next() {
        Some(second) if second.is_ascii_uppercase() => rest.to_owned(),
        _ => format!("{}{}", first.to_ascii_lowercase(), &rest[1..]),
    };
    Some((setter, name))
}

pub struct Emitter<'a> {
    pub classes: &'a Classes<'a>,
    pub data: &'a Data,
    pub plugins: &'a Plugins,
    emitted: BTreeSet<String>,
    methods: RefCell<HashMap<String, Rc<Vec<Method>>>>,
    values: RefCell<HashMap<String, Rc<HashMap<String, Type>>>>,
    convertible: RefCell<HashMap<String, bool>>,
}

impl<'a> Emitter<'a> {
    pub fn new(
        classes: &'a Classes<'a>,
        data: &'a Data,
        plugins: &'a Plugins,
        seeds: Vec<String>,
        depth: usize,
    ) -> Self {
        let mut emitter = Self {
            classes,
            data,
            plugins,
            emitted: BTreeSet::new(),
            methods: RefCell::default(),
            values: RefCell::default(),
            convertible: RefCell::default(),
        };
        emitter.discover(seeds, depth);
        emitter
    }

    pub fn count(&self) -> usize {
        self.emitted.len()
    }

    pub fn has(&self, class: &str) -> bool {
        self.emitted.contains(class)
    }

    fn discover(&mut self, seeds: Vec<String>, depth: usize) {
        fn collect(ty: &Type, found: &mut Vec<String>) {
            match ty {
                Type::Class(name, arguments) => {
                    found.push(name.clone());
                    arguments.iter().for_each(|ty| collect(ty, found));
                }
                Type::Array(inner) => collect(inner, found),
                _ => {}
            }
        }
        let mut queue: VecDeque<(String, usize)> =
            seeds.into_iter().map(|seed| (seed, 0)).collect();
        while let Some((name, level)) = queue.pop_front() {
            if self.emitted.contains(&name) || !name.contains('/') {
                continue;
            }
            let Some(class) = self.classes.get(&name) else {
                continue;
            };
            self.emitted.insert(name);
            let mut parents = Vec::new();
            for parent in class.superclass.iter().chain(&class.interfaces) {
                collect(parent, &mut parents);
            }
            // Ancestors carry inherited members, so they never count as a step further.
            for parent in parents {
                queue.push_front((parent, level));
            }
            if level >= depth {
                continue;
            }
            let mut found = Vec::new();
            for field in &class.fields {
                collect(&field.ty, &mut found);
            }
            for method in &class.methods {
                collect(&method.returns, &mut found);
                for (_, ty) in &method.parameters {
                    collect(ty, &mut found);
                }
            }
            queue.extend(found.into_iter().map(|name| (name, level + 1)));
        }
    }

    /// Every public method of a class, inherited ones included.
    fn all_methods(&self, name: &str) -> Rc<Vec<Method>> {
        if let Some(methods) = self.methods.borrow().get(name) {
            return methods.clone();
        }
        let mut methods = Vec::new();
        if let Some(class) = self.classes.get(name) {
            methods.extend(class.methods.iter().cloned());
            for parent in class.superclass.iter().chain(&class.interfaces) {
                self.inherit(parent, &mut methods);
            }
        }
        let methods = Rc::new(methods);
        self.methods
            .borrow_mut()
            .insert(name.to_owned(), methods.clone());
        methods
    }

    fn inherit(&self, parent: &Type, methods: &mut Vec<Method>) {
        let Type::Class(name, arguments) = parent else {
            return;
        };
        let Some(class) = self.classes.get(name) else {
            return;
        };
        let values = type_arguments(&class, arguments);
        for method in self.all_methods(name).iter() {
            if method.name == "<init>"
                || methods
                    .iter()
                    .any(|known| overload_key(known) == overload_key(method))
            {
                continue;
            }
            let mut method = method.clone();
            method.returns = substitute(&method.returns, &values);
            for (_, ty) in &mut method.parameters {
                *ty = substitute(ty, &values);
            }
            methods.push(method);
        }
    }

    /// Fields and getters readable as properties, inherited ones included.
    fn all_values(&self, name: &str) -> Rc<HashMap<String, Type>> {
        if let Some(values) = self.values.borrow().get(name) {
            return values.clone();
        }
        let mut values = HashMap::new();
        if let Some(class) = self.classes.get(name) {
            for field in class.fields.iter().filter(|field| !field.is_static) {
                values.insert(field.name.clone(), field.ty.clone());
            }
            let methods = self.all_methods(name);
            for method in class.methods.iter().filter(|method| !method.is_static) {
                if let Some((false, bean)) = bean(method)
                    && !methods.iter().any(|method| method.name == bean)
                {
                    values.entry(bean).or_insert_with(|| method.returns.clone());
                }
            }
            for (name, ty) in self.inherited_values(&class) {
                values.entry(name).or_insert(ty);
            }
        }
        let values = Rc::new(values);
        self.values
            .borrow_mut()
            .insert(name.to_owned(), values.clone());
        values
    }

    fn inherited_values(&self, class: &Class) -> HashMap<String, Type> {
        let mut values = HashMap::new();
        for parent in class.superclass.iter().chain(&class.interfaces) {
            let Type::Class(name, arguments) = parent else {
                continue;
            };
            let Some(parent) = self.classes.get(name) else {
                continue;
            };
            let arguments = type_arguments(&parent, arguments);
            for (name, ty) in self.all_values(name).iter() {
                values
                    .entry(name.clone())
                    .or_insert_with(|| substitute(ty, &arguments));
            }
        }
        values
    }

    /// The single abstract method of a functional interface.
    fn lambda(&self, class: &Class) -> Option<Method> {
        if !class.is_interface {
            return None;
        }
        let methods = self.all_methods(&class.name);
        let is_object_method = |name: &str| matches!(name, "equals" | "hashCode" | "toString");
        let mut found = methods
            .iter()
            .filter(|method| method.is_abstract && !is_object_method(&method.name));
        let method = found.next()?;
        found.next().is_none().then(|| method.clone())
    }

    fn ids(&self, registry: &str) -> String {
        if self.data.registries.contains_key(registry) {
            format!("Ids.{} | (string & {{}})", registry_type(registry))
        } else {
            "string".into()
        }
    }

    fn tags(&self, registry: &str) -> String {
        if self.data.tags.contains_key(registry) {
            format!("`#${{Ids.{}Tag}}`", registry_type(registry))
        } else {
            "`#${string}`".into()
        }
    }

    /// What KubeJS converts to a class when a script passes something else.
    /// Follows the aliases of ProbeJS (GPL-3.0, github.com/Prunoideae/ProbeJS).
    fn conversions(&self, module: &mut Module, class: &Class) -> Vec<String> {
        let own = &class.name;
        let first = class
            .type_parameters
            .first()
            .map(|parameter| parameter.name.as_str())
            .unwrap_or("any");
        let mut input = |name: &str| self.class(module, name, &[], true, &HashSet::new());
        let mut result: Vec<String> = match own.as_str() {
            "net/minecraft/world/item/Item" | "net/minecraft/world/level/ItemLike" => {
                vec![self.ids("item")]
            }
            "net/minecraft/world/level/block/Block" => vec![self.ids("block")],
            "net/minecraft/world/level/block/state/BlockState" => vec![self.ids("block")],
            "net/minecraft/world/level/material/Fluid" => vec![self.ids("fluid")],
            "net/minecraft/world/entity/EntityType" => vec![self.ids("entity_type")],
            "net/minecraft/sounds/SoundEvent" => vec![self.ids("sound_event")],
            "net/minecraft/world/effect/MobEffect" => vec![self.ids("mob_effect")],
            "net/minecraft/world/level/biome/Biome" => vec![self.ids("worldgen/biome")],
            "net/minecraft/world/item/enchantment/Enchantment" => vec![self.ids("enchantment")],
            ITEM_STACK => vec![
                self.ids("item"),
                "{ id: Ids.Item, count?: number, components?: object }".into(),
            ],
            INGREDIENT
            | "net/minecraft/advancements/critereon/ItemPredicate"
            | "dev/latvian/mods/kubejs/item/ItemPredicate" => vec![
                input(ITEM_STACK),
                self.tags("item"),
                "`@${string}`".into(),
                "RegExp".into(),
                format!("{}[]", input(INGREDIENT)),
            ],
            SIZED_INGREDIENT => vec![input(INGREDIENT)],
            FLUID_STACK => vec![
                self.ids("fluid"),
                "{ id: Ids.Fluid, amount?: number }".into(),
            ],
            FLUID_INGREDIENT => vec![input(FLUID_STACK), self.tags("fluid"), "RegExp".into()],
            SIZED_FLUID_INGREDIENT => vec![
                input(FLUID_INGREDIENT),
                "{ fluid?: string, tag?: string, amount?: number }".into(),
            ],
            RECIPE_FILTER => vec![
                "RegExp".into(),
                "\"*\"".into(),
                format!("{}[]", input(RECIPE_FILTER)),
                format!(
                    "{{ or?: {filter}[], not?: {filter}, id?: Ids.Recipe | (string & {{}}) | RegExp, \
                     type?: Ids.RecipeType | (string & {{}}), group?: string, mod?: string, \
                     input?: {ingredient}, output?: {ingredient} }}",
                    filter = input(RECIPE_FILTER),
                    ingredient = input(INGREDIENT),
                ),
            ],
            "dev/latvian/mods/kubejs/recipe/match/ReplacementMatch"
            | "dev/latvian/mods/kubejs/recipe/match/ReplacementMatchInfo" => {
                vec![input(INGREDIENT)]
            }
            "dev/latvian/mods/kubejs/block/state/BlockStatePredicate" => vec![
                self.ids("block"),
                self.tags("block"),
                "RegExp".into(),
                "object".into(),
            ],
            COMPONENT | "net/minecraft/network/chat/MutableComponent" => vec![
                "string".into(),
                "number".into(),
                "boolean".into(),
                "{ text?: string, translate?: string, color?: string }".into(),
                format!("{}[]", input(COMPONENT)),
            ],
            "net/minecraft/resources/ResourceLocation"
            | "dev/latvian/mods/kubejs/util/KubeResourceLocation"
            | "net/minecraft/resources/ResourceKey"
            | "net/minecraft/tags/TagKey"
            | "net/minecraft/core/Holder"
            | "net/minecraft/core/component/DataComponentType"
            | "java/util/UUID"
            | "java/util/regex/Pattern"
            | "java/nio/file/Path" => vec!["string".into()],
            "net/minecraft/core/HolderSet" => vec!["string".into(), "string[]".into()],
            "net/minecraft/core/component/DataComponentMap"
            | "net/minecraft/core/component/DataComponentPatch"
            | "net/minecraft/nbt/CompoundTag" => vec!["string".into(), "object".into()],
            "net/minecraft/nbt/Tag" | "com/google/gson/JsonElement" => vec!["any".into()],
            "com/google/gson/JsonObject" => vec!["object".into()],
            "com/google/gson/JsonArray" => vec!["any[]".into()],
            "java/time/Duration"
            | "java/time/temporal/TemporalAmount"
            | "dev/latvian/mods/kubejs/util/TickDuration"
            | "dev/latvian/mods/kubejs/color/KubeColor"
            | "net/minecraft/network/chat/TextColor" => vec!["string".into(), "number".into()],
            "net/minecraft/core/BlockPos"
            | "net/minecraft/core/Vec3i"
            | "net/minecraft/world/phys/Vec3" => {
                vec!["[x: number, y: number, z: number]".into()]
            }
            "net/minecraft/util/valueproviders/IntProvider"
            | "net/minecraft/util/valueproviders/FloatProvider"
            | "net/minecraft/world/level/storage/loot/providers/number/NumberProvider" => {
                vec!["number".into(), "[min: number, max: number]".into()]
            }
            "java/lang/Iterable" | "java/util/Collection" | "java/util/List" | "java/util/Set" => {
                vec![format!("{first}[]")]
            }
            "java/util/Map" => {
                let value = class.type_parameters.get(1).map_or("any", |v| &v.name);
                vec![format!("{{ [key: string]: {value} }}")]
            }
            "java/util/Optional" => vec![first.to_owned()],
            _ => Vec::new(),
        };
        if class.is_enum {
            result.extend(
                class
                    .fields
                    .iter()
                    .filter(|field| field.is_enum_constant)
                    .map(|field| format!("{:?}", field.name.to_lowercase())),
            );
        }
        if let Some(method) = self.lambda(class) {
            let variables = self.variables(class, None);
            let parameters = self.parameters(module, &method, false, &variables);
            let returns = self.ty(module, &method.returns, true, &variables);
            result.push(format!("(({parameters}) => {returns})"));
        }
        if result.is_empty() && self.plugins.converted.contains(own) {
            result.push("any".into());
        }
        result
    }

    fn converts(&self, class: &Class) -> bool {
        if let Some(known) = self.convertible.borrow().get(&class.name) {
            return *known;
        }
        // Conversions refer to each other: the provisional answer stops the recursion.
        let store = |value| {
            self.convertible
                .borrow_mut()
                .insert(class.name.clone(), value)
        };
        store(true);
        let result = !self.conversions(&mut Module::global(), class).is_empty();
        store(result);
        result
    }

    fn variables(&self, class: &Class, method: Option<&Method>) -> HashSet<String> {
        let own = method.map_or(&[][..], |method| &method.type_parameters);
        let outer = match method {
            Some(method) if method.is_static => &[][..],
            _ => &class.type_parameters[..],
        };
        own.iter().chain(outer).map(|p| p.name.clone()).collect()
    }

    fn ty(
        &self,
        module: &mut Module,
        ty: &Type,
        input: bool,
        variables: &HashSet<String>,
    ) -> String {
        match ty {
            Type::Primitive('Z') => "boolean".into(),
            Type::Primitive('C') => "string".into(),
            Type::Primitive('V') => "void".into(),
            Type::Primitive(_) => "number".into(),
            Type::Any => "any".into(),
            Type::Variable(name) if variables.contains(name) => name.clone(),
            Type::Variable(_) => "any".into(),
            Type::Array(inner) => {
                format!("{}[]", group(&self.ty(module, inner, input, variables)))
            }
            Type::Class(name, arguments) => self.class(module, name, arguments, input, variables),
        }
    }

    fn class(
        &self,
        module: &mut Module,
        name: &str,
        arguments: &[Type],
        input: bool,
        variables: &HashSet<String>,
    ) -> String {
        match name {
            "java/lang/String" | "java/lang/CharSequence" | "java/lang/Character" => {
                return "string".into();
            }
            "java/lang/Integer" | "java/lang/Long" | "java/lang/Short" | "java/lang/Byte"
            | "java/lang/Float" | "java/lang/Double" | "java/lang/Number" => {
                return "number".into();
            }
            "java/lang/Boolean" => return "boolean".into(),
            "java/lang/Void" => return "void".into(),
            "java/lang/Object" => return "any".into(),
            "java/lang/Class" if input => return "any".into(),
            _ => {}
        }
        if !self.emitted.contains(name) {
            return "any".into();
        }
        let Some(class) = self.classes.get(name) else {
            return "any".into();
        };
        let suffix = if input && self.converts(&class) {
            "_"
        } else {
            ""
        };
        let symbol = module.name(name, suffix);
        if arguments.is_empty() || arguments.len() != class.type_parameters.len() {
            return symbol;
        }
        let arguments: Vec<String> = arguments
            .iter()
            .map(|argument| self.ty(module, argument, input, variables))
            .collect();
        format!("{symbol}<{}>", arguments.join(", "))
    }

    fn parameters(
        &self,
        module: &mut Module,
        method: &Method,
        input: bool,
        variables: &HashSet<String>,
    ) -> String {
        let mut parameters = &method.parameters[..];
        // Rhino passes its own context itself.
        if let Some((_, Type::Class(name, _))) = parameters.first()
            && self.classes.is_subclass(name, RHINO_CONTEXT)
        {
            parameters = &parameters[1..];
        }
        let last = parameters.len().saturating_sub(1);
        let mut names = HashSet::new();
        let parameters: Vec<String> = parameters
            .iter()
            .enumerate()
            .map(|(index, (name, ty))| {
                let mut name = parameter(name);
                if name.starts_with('"') || !names.insert(name.clone()) {
                    name = format!("arg{index}");
                }
                let ty = self.ty(module, ty, input, variables);
                if method.is_varargs && index == last && ty.ends_with("[]") {
                    format!("...{name}: {ty}")
                } else {
                    format!("{name}: {ty}")
                }
            })
            .collect();
        parameters.join(", ")
    }

    fn type_parameters(
        &self,
        module: &mut Module,
        class: &Class,
        method: Option<&Method>,
    ) -> String {
        let list = method.map_or(&class.type_parameters, |method| &method.type_parameters);
        if list.is_empty() {
            return String::new();
        }
        let variables = self.variables(class, method);
        let list: Vec<String> = list
            .iter()
            .map(|parameter| {
                let bound = parameter
                    .bound
                    .as_ref()
                    .map(|bound| self.ty(module, bound, false, &variables))
                    .filter(|bound| bound != "any")
                    .map_or(String::new(), |bound| format!(" extends {bound}"));
                format!("{}{bound} = any", parameter.name)
            })
            .collect();
        format!("<{}>", list.join(", "))
    }

    fn method(&self, module: &mut Module, class: &Class, method: &Method, out: &mut String) {
        if let Some(info) = &method.info {
            write_doc(out, info);
        }
        let variables = self.variables(class, Some(method));
        let parameters = self.parameters(module, method, true, &variables);
        if method.name == "<init>" {
            let _ = writeln!(out, "    constructor({parameters});");
            return;
        }
        let generics = self.type_parameters(module, class, Some(method));
        let returns = self.ty(module, &method.returns, false, &variables);
        let is_static = if method.is_static { "static " } else { "" };
        let name = property(&method.name);
        let _ = writeln!(
            out,
            "    {is_static}{name}{generics}({parameters}): {returns};"
        );
    }

    /// Rhino makes a member that shares its name with methods both a value and a function.
    fn callable(
        &self,
        module: &mut Module,
        class: &Class,
        methods: &[Method],
        name: &str,
        ty: &str,
    ) -> String {
        let calls: Vec<String> = methods
            .iter()
            .filter(|method| method.name == name)
            .map(|method| {
                let variables = self.variables(class, Some(method));
                let parameters = self.parameters(module, method, true, &variables);
                let returns = self.ty(module, &method.returns, false, &variables);
                format!("({parameters}): {returns}")
            })
            .collect();
        format!("{} & {{ {} }}", group(ty), calls.join("; "))
    }

    fn write_class(&self, module: &mut Module, class: &Class, out: &mut String) {
        let (_, simple) = split(&class.name);
        let generics = self.type_parameters(module, class, None);
        let variables = self.variables(class, None);
        let arguments = if class.type_parameters.is_empty() {
            String::new()
        } else {
            let names: Vec<&str> = class
                .type_parameters
                .iter()
                .map(|p| p.name.as_str())
                .collect();
            format!("<{}>", names.join(", "))
        };

        let mut body = String::new();
        let method_names: HashSet<&str> = class.methods.iter().map(|m| m.name.as_str()).collect();
        let inherited = self.all_methods(&class.name);
        let all_names: HashSet<&str> = inherited.iter().map(|m| m.name.as_str()).collect();
        let field_names: HashSet<&str> = class.fields.iter().map(|f| f.name.as_str()).collect();
        for field in &class.fields {
            if let Some(info) = &field.info {
                write_doc(&mut body, info);
            }
            let is_static = if field.is_static { "static " } else { "" };
            let readonly = if field.is_final { "readonly " } else { "" };
            let shortcut = SHORTCUTS
                .iter()
                .find(|(name, _)| class.name == RECIPES_EVENT && *name == field.name);
            let mut ty = match shortcut {
                Some((name, _)) => format!("Recipes.Shortcuts[{name:?}]"),
                None => self.ty(module, &field.ty, false, &variables),
            };
            if method_names.contains(field.name.as_str()) {
                ty = self.callable(module, class, &class.methods, &field.name, &ty);
            }
            let name = property(&field.name);
            let _ = writeln!(body, "    {is_static}{readonly}{name}: {ty};");
        }

        if class.is_interface {
            body.push_str("    protected constructor();\n");
        } else if !method_names.contains("<init>") {
            body.push_str("    protected constructor();\n");
        }
        let mut inherited_values = self.inherited_values(class);
        inherited_values.retain(|name, _| !field_names.contains(name.as_str()));
        for (name, ty) in &inherited_values {
            let is_method = |method: &&Method| !method.is_static && method.name == *name;
            if class.methods.iter().any(|method| is_method(&method)) {
                let ty = self.ty(module, ty, false, &variables);
                let ty = self.callable(module, class, &inherited, name, &ty);
                let _ = writeln!(body, "    {}: {ty};", property(name));
            }
        }
        for method in &class.methods {
            if !field_names.contains(method.name.as_str())
                && (method.is_static || !inherited_values.contains_key(&method.name))
            {
                if class.name == JAVA_WRAPPER && method.name.ends_with("oadClass") {
                    let _ = writeln!(
                        body,
                        "    static {name}<K extends keyof JavaClasses>(className: K): JavaClasses[K];\n    \
                         static {name}(className: string): any;",
                        name = method.name
                    );
                    continue;
                }
                self.method(module, class, method, &mut body);
            }
        }
        // A TypeScript overload hides every inherited one with the same name.
        let own = class.methods.len();
        let mut parents: HashMap<&str, usize> = HashMap::new();
        for parent in class.superclass.iter().chain(&class.interfaces) {
            if let Type::Class(parent, _) = parent {
                let methods = self.all_methods(parent);
                let names: HashSet<&str> = methods.iter().map(|m| m.name.as_str()).collect();
                for name in &all_names {
                    if names.contains(name) {
                        *parents.entry(name).or_default() += 1;
                    }
                }
            }
        }
        for method in &inherited[own.min(inherited.len())..] {
            let name = method.name.as_str();
            let split = parents.get(name).is_some_and(|count| *count > 1);
            if !field_names.contains(name)
                && !inherited_values.contains_key(name)
                && (method_names.contains(name) || split)
            {
                self.method(module, class, method, &mut body);
            }
        }

        let mut written = HashSet::new();
        for method in class.methods.iter().filter(|method| !method.is_static) {
            let Some((setter, name)) = bean(method) else {
                continue;
            };
            if all_names.contains(name.as_str())
                || field_names.contains(name.as_str())
                || (setter && inherited_values.contains_key(&name))
                || !written.insert((setter, name.clone()))
            {
                continue;
            }
            let property = property(&name);
            if setter {
                let ty = self.ty(module, &method.parameters[0].1, true, &variables);
                let _ = writeln!(body, "    set {property}(value: {ty});");
            } else {
                let ty = if class.name == RECIPES_EVENT && name == "recipes" {
                    "Recipes.All".into()
                } else {
                    self.ty(module, &method.returns, false, &variables)
                };
                let _ = writeln!(body, "    get {property}(): {ty};");
            }
        }

        let parent = class
            .superclass
            .as_ref()
            .map(|parent| self.ty(module, parent, false, &variables))
            .filter(|parent| parent.starts_with('$'));
        let is_abstract = if class.is_abstract || class.is_interface {
            "abstract "
        } else {
            ""
        };
        let _ = write!(out, "  export {is_abstract}class ${simple}{generics}");
        if let Some(parent) = parent {
            let _ = write!(out, " extends {parent}");
        }
        let _ = writeln!(out, " {{\n{body}  }}");

        let mut interfaces: Vec<String> = class
            .interfaces
            .iter()
            .map(|interface| self.ty(module, interface, false, &variables))
            .filter(|interface| interface.starts_with('$'))
            .collect();
        if class.name == "java/util/List" {
            interfaces.push(format!("Array{arguments}"));
        }
        if !interfaces.is_empty() {
            let _ = writeln!(
                out,
                "  export interface ${simple}{generics} extends {} {{}}",
                interfaces.join(", ")
            );
        }
        let conversions = self.conversions(module, class);
        if !conversions.is_empty() {
            let _ = writeln!(
                out,
                "  export type ${simple}_{generics} = ${simple}{arguments} | {};",
                conversions.join(" | ")
            );
        }
    }

    pub fn write(&self, root: &Path) -> Result<()> {
        let mut packages: BTreeMap<&str, Vec<&String>> = BTreeMap::new();
        for name in &self.emitted {
            packages.entry(split(name).0).or_default().push(name);
        }
        for (package, names) in packages {
            let mut module = Module {
                package: Some(package.to_owned()),
                imports: BTreeMap::new(),
                taken: names
                    .iter()
                    .flat_map(|name| {
                        let simple = split(name).1;
                        [format!("${simple}"), format!("${simple}_")]
                    })
                    .collect(),
            };
            let mut body = String::new();
            for name in names {
                if let Some(class) = self.classes.get(name) {
                    self.write_class(&mut module, &class, &mut body);
                }
            }
            let mut text = format!("declare module \"@package/{package}\" {{\n");
            for (from, symbols) in &module.imports {
                let symbols: Vec<String> = symbols
                    .iter()
                    .map(|(symbol, alias)| {
                        if symbol == alias {
                            symbol.clone()
                        } else {
                            format!("{symbol} as {alias}")
                        }
                    })
                    .collect();
                let _ = writeln!(
                    text,
                    "  import {{ {} }} from \"@package/{from}\";",
                    symbols.join(", ")
                );
            }
            text.push_str(&body);
            text.push_str("  export {};\n}\n");
            let path = root.join("@package").join(format!("{package}.d.ts"));
            fs::create_dir_all(path.parent().unwrap())?;
            fs::write(path, text)?;
        }

        let special = root.join("@special");
        fs::create_dir_all(&special)?;
        fs::write(special.join("ids.d.ts"), self.identifiers())?;
        fs::write(special.join("classes.d.ts"), self.java_classes())?;
        fs::write(special.join("recipes.d.ts"), self.recipes())?;
        for (side, name) in [
            (Side::Server, "server"),
            (Side::Client, "client"),
            (Side::Startup, "startup"),
        ] {
            let folder = root.join("@side-only").join(name);
            fs::create_dir_all(&folder)?;
            fs::write(folder.join("globals.d.ts"), self.globals(side))?;
        }
        Ok(())
    }

    fn identifiers(&self) -> String {
        let mut out = String::from("declare namespace Ids {\n");
        let mut union = |name: String, ids: &BTreeSet<String>| {
            let _ = write!(out, "  type {name} = ");
            for (index, id) in ids.iter().enumerate() {
                let _ = write!(out, "{}{id:?}", if index > 0 { " | " } else { "" });
            }
            out.push_str(if ids.is_empty() { "never;\n" } else { ";\n" });
        };
        for (registry, ids) in &self.data.registries {
            union(registry_type(registry), ids);
        }
        for (registry, ids) in &self.data.tags {
            union(format!("{}Tag", registry_type(registry)), ids);
        }
        union("Recipe".into(), &self.data.recipe_ids);
        union("RecipeType".into(), &self.data.recipe_types);
        out.push_str("}\n");
        out
    }

    fn java_classes(&self) -> String {
        let mut out = String::from("interface JavaClasses {\n");
        for name in &self.emitted {
            let _ = writeln!(
                out,
                "  {:?}: typeof {};",
                name.replace('/', "."),
                import(name, &format!("${}", split(name).1))
            );
        }
        out.push_str("}\n");
        out
    }

    fn component(&self, module: &mut Module, component: &Value) -> Option<String> {
        if component.is_null() {
            return None;
        }
        let kind = component
            .as_str()
            .or_else(|| component["type"].as_str())
            .unwrap_or_default();
        let none = HashSet::new();
        let mut inner = |key: &str| self.component(module, &component[key]);
        let nested = [
            inner("component"),
            inner("spread"),
            inner("left"),
            inner("right"),
        ];
        let [element, spread, left, right] = nested;
        let mut input = |name: &str| self.class(module, name, &[], true, &none);
        Some(match kind.trim_start_matches("kubejs:") {
            "ignore" => return None,
            "boolean" => "boolean".into(),
            "int"
            | "long"
            | "float"
            | "double"
            | "non_negative_int"
            | "positive_int"
            | "non_negative_long"
            | "positive_long"
            | "non_negative_float"
            | "positive_float"
            | "non_negative_double"
            | "positive_double"
            | "ticks"
            | "seconds"
            | "minutes"
            | "hours" => "number".into(),
            "string" | "optional_string" | "id" | "character" => "string".into(),
            "crafting_book_category" | "cooking_book_category" => "string".into(),
            "ingredient" | "optional_ingredient" => input(INGREDIENT),
            kind if kind.contains("sized_fluid_ingredient") => input(SIZED_FLUID_INGREDIENT),
            kind if kind.contains("sized_ingredient") => input(SIZED_INGREDIENT),
            kind if kind.contains("fluid_ingredient") => input(FLUID_INGREDIENT),
            kind if kind.contains("fluid_stack") => input(FLUID_STACK),
            kind if kind.contains("item_stack") => input(ITEM_STACK),
            "create:processing_output" => input(ITEM_STACK),
            "create:heat_condition" => "\"none\" | \"heated\" | \"superheated\"".into(),
            "block" | "optional_block" => self.ids("block"),
            "nested_recipe" => input(KUBE_RECIPE),
            "pattern" => format!("{{ [key: string]: {} }}", element?),
            "either" => match (left, right) {
                (Some(left), Some(right)) => format!("{left} | {right}"),
                (left, right) => left.or(right)?,
            },
            // A list also takes a single element.
            "list" => {
                let element = match spread {
                    Some(spread) => match element {
                        Some(element) => format!("{element} | {spread}"),
                        None => spread,
                    },
                    None => element?,
                };
                format!("{}[] | {element}", group(&element))
            }
            _ => "any".into(),
        })
    }

    fn recipes(&self) -> String {
        let module = &mut Module::global();
        module.name(KUBE_RECIPE, "");
        let mut out = String::new();
        let mut namespaces: BTreeMap<String, Vec<(String, String)>> = BTreeMap::new();
        let ids: BTreeSet<&String> = self
            .data
            .schemas
            .keys()
            .filter(|id| !id.contains('/'))
            .chain(&self.data.recipe_types)
            .collect();
        for id in ids {
            let Some((namespace, path)) = id.split_once(':') else {
                continue;
            };
            let call = match recipe_schema(self.data, id) {
                Some(schema) => {
                    let name = property(&format!("{namespace}${}", path.replace('/', "$")));
                    let _ = writeln!(out, "  interface {name} extends $KubeRecipe {{");
                    let mut names = HashSet::new();
                    for key in &schema.keys {
                        let ty = self
                            .component(module, &key.component)
                            .unwrap_or("any".into());
                        for name in key.names.iter().filter(|name| names.insert(*name)) {
                            let _ = writeln!(out, "    {}(value: {ty}): this;", property(name));
                        }
                    }
                    for function in &schema.functions {
                        let _ = writeln!(out, "    {}(): this;", property(function));
                    }
                    out.push_str("  }\n");

                    let find = |name: &String| schema.keys.iter().find(|key| key.name == *name);
                    let signatures: Vec<Vec<&RecipeKey>> = if schema.constructors.is_empty() {
                        vec![schema.keys.iter().filter(|key| !key.excluded).collect()]
                    } else {
                        let lists = schema.constructors.iter();
                        lists
                            .map(|keys| keys.iter().filter_map(find).collect())
                            .collect()
                    };
                    let calls: Vec<String> = signatures
                        .iter()
                        .map(|keys| {
                            let parameters: Vec<String> = keys
                                .iter()
                                .map(|key| {
                                    let optional = if key.optional { "?" } else { "" };
                                    let ty = self.component(module, &key.component);
                                    let ty = ty.unwrap_or("any".into());
                                    format!("{}{optional}: {ty}", parameter(&key.name))
                                })
                                .collect();
                            format!("({}): {name};", parameters.join(", "))
                        })
                        .collect();
                    format!("{{ {} }}", calls.join(" "))
                }
                None => format!("(json: object) => $KubeRecipe"),
            };
            namespaces
                .entry(namespace.to_owned())
                .or_default()
                .push((path.to_owned(), call));
        }
        for (namespace, recipes) in &namespaces {
            let _ = writeln!(
                out,
                "  interface {}Namespace {{",
                registry_type(&camel_case(namespace))
            );
            for (path, call) in recipes {
                let _ = writeln!(out, "    {}: {call};", property(path));
            }
            out.push_str("  }\n");
        }
        let place = |id: &str| {
            let (namespace, path) = id.split_once(':').unwrap_or_default();
            format!(
                "{}Namespace[{path:?}]",
                registry_type(&camel_case(namespace))
            )
        };
        out.push_str("  interface Shortcuts {\n");
        for (name, id) in SHORTCUTS {
            let _ = writeln!(out, "    {name}: {};", place(id));
        }
        out.push_str("  }\n  interface All extends Shortcuts {\n");
        for (namespace, recipes) in &namespaces {
            let _ = writeln!(
                out,
                "    {}: {}Namespace;",
                property(namespace),
                registry_type(&camel_case(namespace))
            );
            for (path, _) in recipes {
                let id = format!("{namespace}:{path}");
                let _ = writeln!(out, "    {}: {};", camel_case(&id), place(&id));
            }
        }
        out.push_str("  }\n");
        format!(
            "declare namespace Recipes {{\n{}{out}}}\n",
            module.aliases()
        )
    }

    fn event(&self, module: &mut Module, event: &Event) -> String {
        let class = self.class(module, &event.class, &[], false, &HashSet::new());
        let handler = format!("handler: (event: {class}) => any");
        let name = property(&event.name);
        let Some(target) = &event.target else {
            return format!("  {name}({handler}): void;\n");
        };
        let target = match target {
            Target::Registry(registry) => self.ids(registry),
            Target::AnyRegistry => {
                let mut names: Vec<String> =
                    self.data.tags.keys().map(|r| format!("{r:?}")).collect();
                names.push("(string & {})".into());
                names.join(" | ")
            }
            Target::Class(name) => {
                let class = self.class(module, name, &[], true, &HashSet::new());
                if class.ends_with('_') {
                    class
                } else {
                    format!("string | {class}")
                }
            }
            Target::Text => "string".into(),
        };
        let mut out = format!(
            "  {name}(target: {target} | {}[], {handler}): void;\n",
            group(&target)
        );
        if !event.target_required {
            out.push_str(&format!("  {name}({handler}): void;\n"));
        }
        out
    }

    fn globals(&self, side: Side) -> String {
        let module = &mut Module::global();
        let mut out = String::new();
        let mut events_out = String::new();
        let mut names = HashSet::new();
        for (name, binding) in &self.plugins.bindings {
            if JS_GLOBALS.contains(&name.as_str()) || !names.insert(name.as_str()) {
                continue;
            }
            let ty = match binding {
                Binding::Class(class) if self.has(class) => {
                    let symbol = format!("${}", split(class).1);
                    format!("typeof {}", import(class, &symbol))
                }
                Binding::Value(Type::Class(class, _)) if self.has(class) => {
                    import(class, &format!("${}", split(class).1))
                }
                Binding::Class(_) => "any".into(),
                Binding::Value(ty) => self.ty(&mut Module::global(), ty, false, &HashSet::new()),
            };
            let _ = writeln!(out, "declare const {name}: {ty};");
        }
        for group in &self.plugins.groups {
            let events: String = group
                .events
                .iter()
                .filter(|event| event.side == side || event.side == Side::Common)
                .map(|event| self.event(module, event))
                .collect();
            if !events.is_empty() {
                let name = &group.name;
                let _ = writeln!(out, "declare const {name}: Events.{name};");
                let _ = writeln!(events_out, "  interface {name} {{\n{events}  }}");
            }
        }
        format!(
            "{out}declare namespace Events {{\n{}{events_out}}}\n",
            module.aliases()
        )
    }
}

fn write_doc(out: &mut String, text: &str) {
    let text = text.replace("*/", "* /").replace('\n', "\n     * ");
    let _ = writeln!(out, "    /** {text} */");
}
