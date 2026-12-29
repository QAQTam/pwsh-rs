mod cim;
mod net;
mod process;
mod service;

pub use process::run_start_process;

use super::{BuiltinContext, BuiltinKind, BuiltinResult, EvalArg};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ErrorAction {
    Continue,
    SilentlyContinue,
    Ignore,
    Stop,
}

impl ErrorAction {
    pub(super) fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "continue" => Some(Self::Continue),
            "silentlycontinue" => Some(Self::SilentlyContinue),
            "ignore" => Some(Self::Ignore),
            "stop" => Some(Self::Stop),
            _ => None,
        }
    }

    pub(super) fn is_silent(self) -> bool {
        matches!(self, Self::SilentlyContinue | Self::Ignore)
    }
}

pub fn run(
    kind: BuiltinKind,
    args: &[EvalArg],
    ctx: &mut BuiltinContext<'_>,
) -> Result<BuiltinResult, String> {
    match kind {
        BuiltinKind::GetProcess => process::run_get_process(args),
        BuiltinKind::StopProcess => process::run_stop_process(args, ctx),
        BuiltinKind::WaitProcess => process::run_wait_process(args, ctx),
        BuiltinKind::GetNetTcpConnection => net::run_get_net_tcp_connection(args),
        BuiltinKind::TestNetConnection => net::run_test_net_connection(args),
        BuiltinKind::ResolveDnsName => net::run_resolve_dns_name(args),
        BuiltinKind::GetPSDrive => cim::run_get_psdrive(args),
        BuiltinKind::GetCimInstance => cim::run_get_cim_instance(args),
        BuiltinKind::GetService => service::run_get_service(args, ctx),
        BuiltinKind::StartService => service::run_start_service(args, ctx),
        BuiltinKind::StopService => service::run_stop_service(args, ctx),
        BuiltinKind::RestartService => service::run_restart_service(args, ctx),
        BuiltinKind::StartProcess => unreachable!("Start-Process is dispatched by Executor"),
        _ => unreachable!(),
    }
}
