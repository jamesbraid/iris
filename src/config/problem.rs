//! What is wrong with a configuration, in a form a program can act on.

use serde::Serialize;
use toml::de::{DeTable, DeValue};

use super::legacy;
use crate::devices::ConfiguredDevice;

/// What sort of thing is wrong. The names are for programs: they do not change, and more may be added.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ProblemCode {
    /// The file is not TOML, or a newer iris wrote it.
    Unreadable,
    /// A key iris does not read, or no longer does.
    UnknownKey,
    /// A value the key does not take.
    InvalidValue,
    /// The machine does not have the part, or the key is another machine's.
    NotOnMachine,
    /// This build of iris leaves the feature out.
    NotInBuild,
    /// Settings that are fine alone and not together.
    Conflict,
    /// The banks cannot be fitted so.
    Memory,
    /// A device with no slot to go in.
    NoSlot,
    MissingFile,
    MissingDirectory,
    /// A file that is not the size of the part it is for.
    WrongSize,
    /// Two listeners, or two parts, on one port or path.
    Clash,
    /// Nothing that stops the machine.
    NoAudio,
}

/// One thing wrong with a configuration.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Problem {
    pub code: ProblemCode,
    /// The key at fault, as `machine.cpus`, `banks[2]` or `devices[0].path`: entries count from 0 as `--config-show` lists them.
    /// Empty where no one key is.
    pub key: String,
    /// The same for a person.
    pub message: String,
}

impl Problem {
    pub fn new(code: ProblemCode, key: impl Into<String>, message: impl Into<String>) -> Problem {
        Problem { code, key: key.into(), message: message.into() }
    }
    /// The same about `key`, unless it names one already.
    pub(crate) fn or_key(self, key: &str) -> Problem {
        if self.key.is_empty() { Problem { key: key.into(), ..self } } else { self }
    }
}

/// Entry `i` of `[[devices]]`, or its `key`.
pub(crate) fn device_key(i: usize, key: &str) -> String {
    if key.is_empty() { format!("devices[{i}]") } else { format!("devices[{i}].{key}") }
}

/// Why a file's text is no configuration.
pub(super) enum ReadError {
    Toml(toml::de::Error),
    Settings(Problem),
}

impl From<toml::de::Error> for ReadError {
    fn from(e: toml::de::Error) -> Self {
        ReadError::Toml(e)
    }
}

impl From<Problem> for ReadError {
    fn from(p: Problem) -> Self {
        ReadError::Settings(p)
    }
}

impl ReadError {
    pub fn into_toml(self, text: &str) -> toml::de::Error {
        match self {
            ReadError::Toml(e) => legacy::name_replacement(e, text),
            ReadError::Settings(p) => serde::de::Error::custom(p.message),
        }
    }

    pub fn into_problem(self, text: &str) -> Problem {
        use ProblemCode as C;
        let e = match self {
            ReadError::Settings(p) => return p,
            ReadError::Toml(e) => e,
        };
        let message = legacy::name_replacement(e.clone(), text).to_string().trim_end().to_string();
        let Ok(doc) = DeTable::parse(text) else { return Problem::new(C::Unreadable, "", message) };
        // A device's error reaches serde as its message alone: read the entries again for the rest.
        let devices = toml::from_str::<toml::Table>(text).ok().and_then(|mut t| t.remove("devices"));
        for (i, d) in devices.iter().flat_map(|d| d.as_array()).flatten().enumerate() {
            match d.as_table().map(|t| ConfiguredDevice::read(t.clone())) {
                Some(Err(p)) if p.message == e.message() => return Problem { key: device_key(i, &p.key), message, ..p },
                _ => {}
            }
        }
        let code = if e.message().starts_with("unknown field") { C::UnknownKey } else { C::InvalidValue };
        Problem::new(code, e.span().and_then(|at| key_at(doc.get_ref(), at.start)).unwrap_or_default(), message)
    }
}

/// The key of `table` at byte `at` of the text, or whose value is.
fn key_at(table: &DeTable, at: usize) -> Option<String> {
    table.iter().find_map(|(key, value)| {
        let name = key.get_ref();
        let here = || (key.span().contains(&at) || value.span().contains(&at)).then(|| name.to_string());
        below(value.get_ref(), at).map(|rest| format!("{name}{rest}")).or_else(here)
    })
}

fn below(value: &DeValue, at: usize) -> Option<String> {
    match value {
        DeValue::Table(t) => key_at(t, at).map(|key| format!(".{key}")),
        DeValue::Array(a) => a.iter().enumerate().find_map(|(i, v)| {
            let here = || v.span().contains(&at).then(String::new);
            below(v.get_ref(), at).or_else(here).map(|rest| format!("[{i}]{rest}"))
        }),
        _ => None,
    }
}
