use crate::ast::*;
use crate::builtins::{preflight_builtin, resolve_builtin};
use crate::coreutils::CoreutilsBridge;
use crate::dotnet;
use crate::methods;
use crate::platform;

use super::Executor;

fn arg_literal(arg: &CommandArg) -> Option<String> {
    match arg {
        CommandArg::Word(w) => w.as_simple_literal().map(str::to_string),
        _ => None,
    }
}

impl Executor {
    // --- Recursive static preflight check (zero side effects before fallback) ---

    pub(super) fn preflight_script(&mut self, script: &Script) -> Result<(), String> {
        for stmt in &script.statements {
            self.preflight_statement(stmt)?;
        }
        Ok(())
    }

    fn preflight_statement(&mut self, stmt: &Statement) -> Result<(), String> {
        match stmt {
            Statement::Chain(c) => self.preflight_chain(c),
            Statement::Param(params) => {
                for p in params {
                    if let Some(ref d) = p.default {
                        self.preflight_expr(d)?;
                    }
                }
                Ok(())
            }
            Statement::NamedBlocks {
                begin,
                process,
                end,
                clean,
            } => {
                if let Some(b) = begin {
                    self.preflight_script(b)?;
                }
                if let Some(p) = process {
                    self.preflight_script(p)?;
                }
                if let Some(e) = end {
                    self.preflight_script(e)?;
                }
                if let Some(c) = clean {
                    self.preflight_script(c)?;
                }
                Ok(())
            }
            Statement::Function(def) => {
                // Register function name so callers in the same script recognize it,
                // but defer preflighting the body until invocation (matching real PowerShell).
                // This avoids failing on uncalled helper functions containing rare .NET types or cmdlets.
                self.preflight_fns.insert(def.name.to_ascii_lowercase());
                for p in &def.params {
                    if let Some(ref d) = p.default {
                        self.preflight_expr(d)?;
                    }
                }
                Ok(())
            }
            Statement::If {
                branches,
                else_branch,
            } => {
                for (cond, body) in branches {
                    self.preflight_expr(cond)?;
                    self.preflight_script(body)?;
                }
                if let Some(eb) = else_branch {
                    self.preflight_script(eb)?;
                }
                Ok(())
            }
            Statement::ForEach { iterable, body, .. } => {
                self.preflight_expr(iterable)?;
                self.preflight_script(body)
            }
            Statement::For {
                init,
                cond,
                step,
                body,
            } => {
                if let Some(i) = init {
                    self.preflight_statement(i)?;
                }
                if let Some(c) = cond {
                    self.preflight_expr(c)?;
                }
                if let Some(s) = step {
                    self.preflight_statement(s)?;
                }
                self.preflight_script(body)
            }
            Statement::While { cond, body } => {
                self.preflight_expr(cond)?;
                self.preflight_script(body)
            }
            Statement::Do { body, cond, .. } => {
                self.preflight_script(body)?;
                self.preflight_expr(cond)
            }
            Statement::Switch { expr, clauses, .. } => {
                self.preflight_expr(expr)?;
                for (pat, body) in clauses {
                    if let SwitchPattern::Value(e) = pat {
                        self.preflight_expr(e)?;
                    }
                    self.preflight_script(body)?;
                }
                Ok(())
            }
            Statement::Try {
                try_body,
                catches,
                finally_body,
            } => {
                self.preflight_script(try_body)?;
                for c in catches {
                    self.preflight_script(&c.body)?;
                }
                if let Some(fb) = finally_body {
                    self.preflight_script(fb)?;
                }
                Ok(())
            }
            Statement::Trap { body, .. } => self.preflight_script(body),
            Statement::Throw(expr) | Statement::Return(expr) => {
                if let Some(e) = expr {
                    self.preflight_expr(e)?;
                }
                Ok(())
            }
            Statement::Break | Statement::Continue => Ok(()),
        }
    }

    fn preflight_chain(&mut self, chain: &Chain) -> Result<(), String> {
        self.preflight_pipeline(&chain.first)?;
        for (_, p) in &chain.rest {
            self.preflight_pipeline(p)?;
        }
        Ok(())
    }

    fn preflight_assign_target(&mut self, target: &AssignTarget) -> Result<(), String> {
        match target {
            AssignTarget::Env(_)
            | AssignTarget::Var(_)
            | AssignTarget::ScopedVar { .. }
            | AssignTarget::TypedVar { .. }
            | AssignTarget::DynamicTypedVar { .. }
            | AssignTarget::Discard
            | AssignTarget::Member { .. } => Ok(()),
            AssignTarget::Index { index, .. } => self.preflight_expr(index),
            AssignTarget::StaticMember { target, property } => {
                if let Expr::TypeLiteral(tname) = target {
                    if !dotnet::registry().has_type(tname) {
                        return Err(format!(
                            ".NET static member access '[{}]::{}'",
                            tname, property
                        ));
                    }
                }
                self.preflight_expr(target)
            }
            AssignTarget::Multi(targets) => {
                for t in targets {
                    self.preflight_assign_target(t)?;
                }
                Ok(())
            }
        }
    }

    fn preflight_assign_rhs(&mut self, value: &AssignRhs) -> Result<(), String> {
        match value {
            AssignRhs::Expr(e) => self.preflight_expr(e),
            AssignRhs::Pipeline(p) => self.preflight_pipeline(p),
            AssignRhs::Statement(s) => self.preflight_statement(s),
            AssignRhs::NestedAssign { target, value, .. } => {
                self.preflight_assign_target(target)?;
                self.preflight_assign_rhs(value)
            }
        }
    }

    fn preflight_pipeline(&mut self, pipeline: &Pipeline) -> Result<(), String> {
        for elem in &pipeline.elements {
            match &elem.kind {
                ElementKind::Assign { target, value, .. } => {
                    self.preflight_assign_target(target)?;
                    self.preflight_assign_rhs(value)?;
                }
                ElementKind::Exit { code } => {
                    if let Some(e) = code {
                        self.preflight_expr(e)?;
                    }
                }
                ElementKind::Expr(e) => self.preflight_expr(e)?,
                ElementKind::Command(cmd) => {
                    // Preflight nested expressions and script blocks in args
                    for arg in &cmd.args {
                        self.preflight_command_arg(arg)?;
                    }

                    match &cmd.target {
                        CommandTarget::ScriptBlock(sb) => {
                            self.preflight_script(sb)?;
                            continue;
                        }
                        CommandTarget::Expr(e) => {
                            self.preflight_expr(e)?;
                            continue;
                        }
                        CommandTarget::Word(w) => {
                            self.preflight_word(w)?;
                            // Allow `& $scriptBlock` or `. $scriptBlock`
                            if cmd.invoke_mode != InvokeMode::Normal
                                && !w.quoted
                                && matches!(
                                    w.parts.as_slice(),
                                    [WordPart::Var(_) | WordPart::ScopedVar(_, _)]
                                )
                            {
                                continue;
                            }
                        }
                    }

                    let cmd_name = match &cmd.target {
                        CommandTarget::Word(w) => w
                            .as_simple_literal()
                            .map(|s| s.to_string())
                            .unwrap_or_default(),
                        _ => unreachable!(),
                    };
                    if cmd_name.is_empty() {
                        return Err("dynamic command name".into());
                    }

                    let expanded = self.expand_alias(&cmd_name, true);
                    let effective = match &expanded {
                        super::AliasExpand::Redirect(target) if !target.is_empty() => {
                            target.clone()
                        }
                        _ => cmd_name.clone(),
                    };
                    self.note_alias_mutation(&effective, &cmd.args);
                    if matches!(expanded, super::AliasExpand::Unchecked) {
                        continue;
                    }

                    let mut skip_builtin_alias = matches!(expanded, super::AliasExpand::Hidden);
                    let resolved_name = match self.expand_alias(&cmd_name, true) {
                        super::AliasExpand::Redirect(target) if !target.is_empty() => target,
                        super::AliasExpand::Unchecked => continue,
                        super::AliasExpand::Hidden => {
                            skip_builtin_alias = true;
                            cmd_name.clone()
                        }
                        _ => cmd_name.clone(),
                    };
                    let lower_cmd = resolved_name.to_ascii_lowercase();
                    if self.functions.contains_key(&lower_cmd)
                        || self.preflight_fns.contains(&lower_cmd)
                    {
                        // User-defined PowerShell function!
                    } else if let Some(builtin) = resolve_builtin(&resolved_name).filter(|_| {
                        !(skip_builtin_alias
                            && crate::builtins::core::builtin_alias_only(&resolved_name))
                    }) {
                        let has_splat = cmd.args.iter().any(|a| matches!(a, CommandArg::Splat(_)));
                        let raw_flags: Vec<Option<String>> = cmd
                            .args
                            .iter()
                            .map(|a| match a {
                                CommandArg::Word(w) => w.as_simple_literal().map(String::from),
                                _ => None,
                            })
                            .collect();
                        let overlapped = CoreutilsBridge::is_overlapped_alias(&resolved_name);
                        if has_splat {
                            // Runtime splatting `@params` expands dynamically before runtime preflight.
                        } else if overlapped
                            && CoreutilsBridge::prefer_coreutils(&self.env_map)
                            && self
                                .coreutils
                                .resolve(&resolved_name, &self.cwd, &self.env_map)
                                .is_some()
                        {
                            // Explicit GNU-first mode (`PS_PREFER_COREUTILS=1`).
                        } else if let Err(err) =
                            preflight_builtin(builtin, &resolved_name, &raw_flags)
                        {
                            if overlapped
                                && self
                                    .coreutils
                                    .resolve(&resolved_name, &self.cwd, &self.env_map)
                                    .is_some()
                            {
                                // Smart bilingual routing for GNU flags (e.g. `ls -la`, `rm -rf`, `cat -n`).
                            } else {
                                return Err(err);
                            }
                        }
                    } else if let Some(_exe_path) =
                        platform::resolve_executable(&resolved_name, &self.cwd, self.path_env())
                    {
                        // External executable OR native `.ps1` script!
                    } else if self
                        .coreutils
                        .resolve(&resolved_name, &self.cwd, &self.env_map)
                        .is_some()
                    {
                        // Handled natively via microsoft/coreutils multi-call binary (including `la`/`ll`)!
                    } else {
                        return Err(format!(
                            "unknown command '{}' (may be cmdlet/alias/function)",
                            cmd_name
                        ));
                    }
                }
            }
        }
        Ok(())
    }

    fn note_alias_mutation(&mut self, cmd_name: &str, args: &[CommandArg]) {
        use crate::builtins::core::SessionAlias;

        let lower = cmd_name.to_ascii_lowercase();
        let creating = matches!(lower.as_str(), "set-alias" | "sal" | "new-alias" | "nal");
        let removing = lower == "remove-alias";
        if !creating && !removing {
            return;
        }
        let mut name: Option<String> = None;
        let mut value: Option<String> = None;
        let mut i = 0;
        while i < args.len() {
            let Some(lit) = arg_literal(&args[i]) else {
                i += 1;
                continue;
            };
            let flag = lit.to_ascii_lowercase();
            if matches!(
                flag.as_str(),
                "-name" | "-value" | "-scope" | "-option" | "-description"
            ) {
                let next = args.get(i + 1).and_then(arg_literal);
                match flag.as_str() {
                    "-name" => name = next,
                    "-value" => value = next.or(Some(String::new())),
                    _ => {}
                }
                i += 2;
                continue;
            }
            if matches!(flag.as_str(), "-force" | "-passthru") {
                i += 1;
                continue;
            }
            if lit.starts_with('-') {
                i += 1;
                continue;
            }
            if name.is_none() {
                name = Some(lit);
            } else if value.is_none() && creating {
                value = Some(lit);
            }
            i += 1;
        }
        let Some(name) = name else {
            return;
        };
        let key = name.to_ascii_lowercase();
        if removing {
            self.preflight_aliases.insert(
                key,
                SessionAlias {
                    name,
                    definition: None,
                },
            );
        } else {
            self.preflight_aliases.insert(
                key,
                SessionAlias {
                    name,
                    definition: Some(value.unwrap_or_default()),
                },
            );
        }
    }

    fn preflight_command_arg(&mut self, arg: &CommandArg) -> Result<(), String> {
        match arg {
            CommandArg::Word(w) => self.preflight_word(w),
            CommandArg::Expr(e) => self.preflight_expr(e),
            CommandArg::ScriptBlock(s) => self.preflight_script(s),
            CommandArg::Splat(_) | CommandArg::Verbatim(_) => Ok(()),
            CommandArg::List(items) => {
                for it in items {
                    self.preflight_command_arg(it)?;
                }
                Ok(())
            }
        }
    }

    fn preflight_word(&mut self, word: &Word) -> Result<(), String> {
        for part in &word.parts {
            if let WordPart::SubExpr(s) = part {
                self.preflight_script(s)?;
            }
        }
        Ok(())
    }

    fn preflight_expr(&mut self, expr: &Expr) -> Result<(), String> {
        match expr {
            Expr::Null
            | Expr::Bool(_)
            | Expr::Int(_)
            | Expr::Float(_)
            | Expr::Var(_)
            | Expr::ScopedVar(_, _)
            | Expr::EnvVar(_)
            | Expr::UsingVar(_)
            | Expr::TypeLiteral(_) => Ok(()),
            Expr::String(w) => self.preflight_word(w),
            Expr::ArrayLiteral(items) => {
                for e in items {
                    self.preflight_expr(e)?;
                }
                Ok(())
            }
            Expr::ArraySubExpr(s) | Expr::SubExpr(s) | Expr::ScriptBlock(s) => {
                self.preflight_script(s)
            }
            Expr::Hashtable(pairs) => {
                for (_, v) in pairs {
                    self.preflight_expr(v)?;
                }
                Ok(())
            }
            Expr::Paren(chain) => self.preflight_chain(chain),
            Expr::Cast { expr, .. }
            | Expr::DynamicCast { expr, .. }
            | Expr::Unary { expr, .. }
            | Expr::Member { target: expr, .. }
            | Expr::NullMember { target: expr, .. } => self.preflight_expr(expr),
            Expr::Binary { lhs, rhs, .. } => {
                self.preflight_expr(lhs)?;
                self.preflight_expr(rhs)
            }
            Expr::Ternary {
                cond,
                then_expr,
                else_expr,
            } => {
                self.preflight_expr(cond)?;
                self.preflight_expr(then_expr)?;
                self.preflight_expr(else_expr)
            }
            Expr::DynamicMember {
                target, property, ..
            } => {
                self.preflight_expr(target)?;
                self.preflight_expr(property)
            }
            Expr::DynamicMethodCall {
                target,
                method,
                args,
                ..
            } => {
                self.preflight_expr(target)?;
                self.preflight_expr(method)?;
                for a in args {
                    self.preflight_expr(a)?;
                }
                Ok(())
            }
            Expr::Index { target, index } | Expr::NullIndex { target, index } => {
                self.preflight_expr(target)?;
                self.preflight_expr(index)
            }
            Expr::MethodCall {
                target,
                method,
                args,
                ..
            } => {
                if !methods::is_supported_method(method)
                    && !dotnet::is_known_dotnet_instance_method(method)
                {
                    return Err(format!("method invocation '.{}()'", method));
                }
                self.preflight_expr(target)?;
                for a in args {
                    self.preflight_expr(a)?;
                }
                Ok(())
            }
            Expr::StaticMember { target, property } => {
                if let Expr::TypeLiteral(tname) = target.as_ref() {
                    if !dotnet::registry().has_type(tname) {
                        return Err(format!(
                            ".NET static member access '[{}]::{}'",
                            tname, property
                        ));
                    }
                }
                self.preflight_expr(target)
            }
            Expr::StaticMethodCall {
                target,
                method,
                args,
            } => {
                if let Expr::TypeLiteral(tname) = target.as_ref() {
                    if !dotnet::registry().has_type(tname) {
                        return Err(format!(
                            ".NET static member access '[{}]::{}()'",
                            tname, method
                        ));
                    }
                }
                self.preflight_expr(target)?;
                for a in args {
                    self.preflight_expr(a)?;
                }
                Ok(())
            }
            Expr::PostfixStep { .. } | Expr::PrefixStep { .. } | Expr::MemberStep { .. } => Ok(()),
        }
    }
}
