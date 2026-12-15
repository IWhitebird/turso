//! Calls of the functions that the resolver chooses the row of.

use crate::catalog::{pg_type_name, pg_type_oid};
use crate::error::{not_supported, sqlstate_error, sqlstate_error_with_hint};
use crate::functions::undefined_function;
use crate::operators::{engine_type_oid, operand_type_name};
use crate::procs::{is_resolved, proc_with_oid, procs_named, Proc, UNIMPLEMENTED_SOURCES};
use crate::resolve::{
    resolve_function, ArgCoercion, ArgType, PgCatalog, Reason, Resolution, ResolveError,
    ResolvedCall,
};
use turso_core::ast;
use turso_core::dialect::{ChosenFunction, FunctionChoice, OperandType};
use turso_core::{LimboError, Result};
use turso_pg_parser::sqlstate::SQLSTATE_INDETERMINATE_DATATYPE;

/// Chooses the `pg_proc` row of the call, as PostgreSQL does, when the
/// frontend runs the function under the `prosrc` of its rows. The call then
/// runs that function, with each argument cast as the coercion of the row
/// says. `None` for any other function. A call of one of these functions that
/// the resolver cannot choose fails: with 42883 when an argument has no type
/// that `pg_type` has a row for here, and with 0A000 for a call that the
/// resolver does not handle yet.
pub(crate) fn choose(name: &str, arguments: &[OperandType]) -> Result<Option<FunctionChoice>> {
    if !is_resolved(name) {
        return Ok(None);
    }
    if let Some(source) = any_variadic_source(name, arguments.len()) {
        // PostgreSQL casts no argument of `VARIADIC "any"`, so a value of any
        // type fits, also an enum or a record.
        for (index, argument) in arguments.iter().enumerate() {
            if matches!(argument, OperandType::Unnamed) {
                argument_type(name, index, argument)?;
            }
        }
        return Ok(Some(FunctionChoice::Chosen(ChosenFunction {
            function: Some(source.to_string()),
            cast_args: Vec::new(),
            cast_result: None,
        })));
    }
    let no_function = || {
        let names: Vec<String> = arguments.iter().map(operand_type_name).collect();
        let names: Vec<&str> = names.iter().map(String::as_str).collect();
        undefined_function(name, &names)
    };
    let mut argument_types = Vec::with_capacity(arguments.len());
    for (index, argument) in arguments.iter().enumerate() {
        match argument_type(name, index, argument)? {
            Some(argument_type) => argument_types.push(argument_type),
            None => return Err(no_function()),
        }
    }
    let given = argument_types.len();
    let call = match resolve_function(
        &PgCatalog,
        crate::resolve::FunctionName::built_in(name),
        &argument_types,
    ) {
        Resolution::Resolved(call) => call,
        Resolution::Unsupported(Reason::Defaults) if TAKES_OMITTED_DEFAULTS.contains(&name) => {
            resolve_with_defaults(name, &mut argument_types)?
        }
        Resolution::Unsupported(reason) => {
            return Err(not_supported(format!(
                "{name}() with arguments of these types ({reason:?})"
            )))
        }
        Resolution::Error(error) => return Err(resolve_error(&error)),
    };
    if call.variadic.is_some() {
        return Err(not_supported(format!("{name}() with a variadic parameter")));
    }
    let row = proc_with_oid(call.oid)
        .expect("PROCS has every row that pg_proc has of a resolved function");
    if UNIMPLEMENTED_SOURCES.contains(&row.source) {
        return Err(not_supported(format!(
            "{name}() with arguments of these types"
        )));
    }
    let mut cast_args = Vec::with_capacity(given);
    for (coercion, &parameter) in call.coercions.iter().zip(&call.parameter_types).take(given) {
        cast_args.push(match coercion {
            ArgCoercion::None => None,
            _ => Some(cast_type(parameter).ok_or_else(|| {
                not_supported(format!("{name}() with an argument cast to this type"))
            })?),
        });
    }
    Ok(Some(FunctionChoice::Chosen(ChosenFunction {
        function: Some(row.source.to_string()),
        cast_args,
        cast_result: None,
    })))
}

/// The functions whose implementation takes a call without its trailing
/// parameters that have defaults, and uses the defaults itself.
// FIXME(pg-defaults): The resolver leaves a call that omits parameters with
// defaults to the frontend (Reason::Defaults). Resolving such calls, with the
// defaults of pg_proc.proargdefaults written into the call, replaces this list.
const TAKES_OMITTED_DEFAULTS: &[&str] = &["jsonb_strip_nulls"];

/// Resolves a call of `name` that omits trailing parameters with defaults as
/// the call that also gives them, by the types of those parameters. The
/// function runs with the arguments of the call only.
fn resolve_with_defaults(name: &str, argument_types: &mut Vec<ArgType>) -> Result<ResolvedCall> {
    let given = argument_types.len();
    let rows: Vec<_> = procs_named(name)
        .iter()
        .filter(|row| row.arg_types.len() > given)
        .collect();
    let [row] = rows.as_slice() else {
        return Err(not_supported(format!(
            "{name}() with arguments of these types (Defaults)"
        )));
    };
    argument_types.extend(
        row.arg_types[given..]
            .iter()
            .map(|&oid| ArgType::Known(oid)),
    );
    match resolve_function(
        &PgCatalog,
        crate::resolve::FunctionName::built_in(name),
        argument_types,
    ) {
        Resolution::Resolved(call) => Ok(call),
        Resolution::Unsupported(reason) => Err(not_supported(format!(
            "{name}() with arguments of these types ({reason:?})"
        ))),
        Resolution::Error(error) => Err(resolve_error(&error)),
    }
}

/// The `prosrc` of the row of `name` that a call with `arg_count` arguments
/// runs, when each row of `name` takes only `VARIADIC "any"` or no argument,
/// as json_build_array does. None for any other function.
fn any_variadic_source(name: &str, arg_count: usize) -> Option<&'static str> {
    let any = crate::resolve::catalog::ANYOID;
    let rows = procs_named(name);
    let takes_any = |row: &Proc| row.variadic_type == any && row.arg_types == [any];
    if !rows
        .iter()
        .all(|row| takes_any(row) || row.arg_types.is_empty())
    {
        return None;
    }
    rows.iter()
        .find(|row| {
            if arg_count == 0 {
                row.arg_types.is_empty()
            } else {
                takes_any(row)
            }
        })
        .map(|row| row.source)
}

/// The type the resolver is given for an argument, or `None` for a type that
/// `pg_type` has no row for here: an enum, a record, or an engine type that
/// stands for no one type.
///
/// FIXME(pg-expression-types): A value that has no type, such as a NULL, a
/// subquery or a column of a table that is not STRICT, fails here, and an
/// engine type is read as the PostgreSQL type it most often stands for. Typing
/// every value removes both.
pub(crate) fn argument_type(
    name: &str,
    index: usize,
    argument: &OperandType,
) -> Result<Option<ArgType>> {
    let (oid, array_dimensions) = match argument {
        OperandType::StringLiteral(_) | OperandType::Untyped | OperandType::Null => {
            return Ok(Some(ArgType::Unknown))
        }
        OperandType::Registered(ty) => match pg_type_oid(&ty.name) {
            Some(oid) => (oid, ty.array_dimensions),
            None => return Ok(None),
        },
        OperandType::Engine {
            ty,
            array_dimensions,
        } => match engine_type_oid(*ty) {
            Some(oid) => (oid, *array_dimensions),
            None => return Ok(None),
        },
        OperandType::Unnamed => {
            return Err(sqlstate_error(
                SQLSTATE_INDETERMINATE_DATATYPE,
                format!(
                    "could not determine data type of argument {} of {name}()",
                    index + 1
                ),
                None,
            ))
        }
        OperandType::Enum(_) | OperandType::Record => return Ok(None),
    };
    if array_dimensions == 0 {
        return Ok(Some(ArgType::Known(oid)));
    }
    Ok(crate::pg_type::built_in_type(oid)
        .map(|ty| ty.array_oid)
        .filter(|oid| *oid != 0)
        .map(ArgType::Known))
}

/// The type to cast an argument to, `None` for a type that has no name here.
fn cast_type(oid: i64) -> Option<ast::Type> {
    Some(ast::Type {
        name: pg_type_name(oid)?.to_string(),
        size: None,
        array_dimensions: 0,
    })
}

pub(crate) fn resolve_error(error: &ResolveError) -> LimboError {
    match error.hint() {
        Some(hint) => sqlstate_error_with_hint(error.sqlstate(), error.message(), hint),
        None => sqlstate_error(error.sqlstate(), error.message(), None),
    }
}
