use std::any::Any;
use std::collections::BTreeSet;

use serde::Serialize;

use crate::{ActivityFunction, ModuleSpec, Result, StorageError};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FunctionOperation {
    Read,
    Project,
    Sync,
    Import,
    Status,
    Emit,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ModelAccess {
    None,
    LinkedStatus,
    SelectedAccount,
    DisplaySelectedAccount,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
pub struct ConnectorFunction {
    pub id: &'static str,
    pub label: &'static str,
    pub icon: &'static str,
    pub purpose: &'static str,
    pub operation: FunctionOperation,
    pub resource: Option<&'static str>,
    pub input_schema: &'static str,
    pub output_schema: &'static str,
    pub event_export: Option<&'static str>,
    pub export_id: Option<&'static str>,
    pub model_access: ModelAccess,
}

/// Describes the wire contract for a module's executable handler.
pub trait ModuleFunction: Any + Send + Sync {
    const MODULE: &'static str;
    const FUNCTION: ConnectorFunction;
}

#[derive(Clone, Copy, Debug, Serialize)]
#[serde(transparent)]
pub struct RegisteredFunction {
    pub descriptor: ConnectorFunction,
    #[serde(skip)]
    module: &'static str,
    #[serde(skip)]
    handler: &'static (dyn Any + Send + Sync),
    #[serde(skip)]
    pub(crate) activity: Option<&'static ActivityFunction>,
}

impl RegisteredFunction {
    pub const fn new<F: ModuleFunction>(handler: &'static F) -> Self {
        Self::named(F::MODULE, F::FUNCTION, handler)
    }

    pub(crate) const fn named<F: Any + Send + Sync>(
        module: &'static str,
        descriptor: ConnectorFunction,
        handler: &'static F,
    ) -> Self {
        Self {
            descriptor,
            module,
            handler,
            activity: None,
        }
    }

    pub(crate) const fn with_activity(mut self, activity: &'static ActivityFunction) -> Self {
        self.activity = Some(activity);
        self
    }

    pub(crate) fn belongs_to(&self, module: &str) -> bool {
        self.module == module
    }
}

impl ModuleSpec {
    pub fn named_function<F: Any + Send + Sync>(&self, id: &str) -> Result<&'static F> {
        self.functions
            .iter()
            .find(|entry| entry.belongs_to(&self.id) && entry.descriptor.id == id)
            .and_then(|entry| entry.handler.downcast_ref::<F>())
            .ok_or(StorageError::NotFound)
    }

    pub fn function<F: ModuleFunction>(&self) -> Result<&'static F> {
        self.functions
            .iter()
            .filter(|entry| entry.module == self.id && entry.descriptor == F::FUNCTION)
            .find_map(|entry| entry.handler.downcast_ref::<F>())
            .ok_or(StorageError::NotFound)
    }

    pub(crate) fn validate_functions(&self) -> Result<()> {
        let invalid = || StorageError::Invalid("invalid module function contract".into());
        let mut functions = BTreeSet::new();
        for registration in self.functions {
            let function = &registration.descriptor;
            if registration.module != self.id
                || function.id.is_empty()
                || !functions.insert(function.id)
                || function.label.trim().is_empty()
                || function.purpose.trim().is_empty()
                || function.input_schema.is_empty()
                || function.output_schema.is_empty()
                || function.resource.is_some_and(|name| {
                    !self.resources.iter().any(|resource| resource.name == name)
                })
            {
                return Err(invalid());
            }
            for id in [function.event_export, function.export_id]
                .into_iter()
                .flatten()
            {
                let export = self
                    .exports
                    .iter()
                    .find(|export| {
                        export.id == id && Some(export.resource.as_str()) == function.resource
                    })
                    .ok_or_else(invalid)?;
                registration
                    .activity
                    .ok_or_else(invalid)?
                    .validate(export)?;
            }
        }
        Ok(())
    }
}
