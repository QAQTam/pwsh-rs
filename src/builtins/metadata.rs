use std::collections::HashMap;
use std::sync::OnceLock;

use serde_json::json;

use super::{BuiltinKind, is_param, resolve_flag};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FlagPolicy {
    /// Strict flag check; value flags consume the following argument.
    Strict,
    /// Strict flag check with PowerShell prefix disambiguation (`resolve_flag`, len >= 3).
    StrictPrefix,
    /// Scan every arg without skipping after value flags (e.g. Where-Object, ForEach-Object, Out-String).
    ScanAll,
    /// Only treat `-flag` starting with an ASCII letter as a flag (allows numeric/symbol tokens like `-1`).
    AlphaStrict,
    /// Accept any flag or positional argument (e.g. variable cmdlets, New-Object, Write-Warning/Error/Verbose/Debug/Info).
    Permissive,
    /// Reject any argument at all (Out-Null, New-Guid, Get-Location, Pop-Location).
    NoArgs,
    /// Allow 0 or 1 positional arg, or `-Path`/`-LiteralPath <val>` (Set-Location, Push-Location).
    PathOnly,
    /// Strict flag check, plus require at least one arg unless invoked via one of the listed aliases.
    StrictRequireArgsUnlessAlias(&'static [&'static str]),
    /// Scan every arg, accept only listed switches and reject positional args (refreshenv).
    SwitchesOnly,
}

#[derive(Debug, Clone, Copy)]
pub struct CmdletSpec {
    pub kind: BuiltinKind,
    pub name: &'static str,
    pub module: &'static str,
    pub aliases: &'static [&'static str],
    pub switches: &'static [&'static str],
    pub values: &'static [&'static str],
    pub policy: FlagPolicy,
}

const CORE: &str = "Microsoft.PowerShell.Core";
const UTILITY: &str = "Microsoft.PowerShell.Utility";
const MANAGEMENT: &str = "Microsoft.PowerShell.Management";
const ARCHIVE: &str = "Microsoft.PowerShell.Archive";
const CIM: &str = "CimCmdlets";
const NET_TCPIP: &str = "NetTCPIP";
const DNS_CLIENT: &str = "DnsClient";
const PWSH_RS: &str = "pwsh-rs";

/// Single source of truth for all built-in cmdlets:
/// canonical name, module, aliases, switch/value parameters, and preflight validation policy.
pub const CMDLET_SPECS: &[CmdletSpec] = &[
    // --- Core ---
    CmdletSpec {
        kind: BuiltinKind::WriteOutput,
        name: "Write-Output",
        module: UTILITY,
        aliases: &["echo", "write"],
        switches: &["-noenumerate"],
        values: &["-inputobject"],
        policy: FlagPolicy::AlphaStrict,
    },
    CmdletSpec {
        kind: BuiltinKind::WriteHost,
        name: "Write-Host",
        module: UTILITY,
        aliases: &[],
        switches: &["-nonewline"],
        values: &[
            "-object",
            "-separator",
            "-foregroundcolor",
            "-backgroundcolor",
        ],
        policy: FlagPolicy::AlphaStrict,
    },
    CmdletSpec {
        kind: BuiltinKind::WriteWarning,
        name: "Write-Warning",
        module: UTILITY,
        aliases: &[],
        switches: &[],
        values: &["-message"],
        policy: FlagPolicy::Permissive,
    },
    CmdletSpec {
        kind: BuiltinKind::WriteError,
        name: "Write-Error",
        module: UTILITY,
        aliases: &[],
        switches: &[],
        values: &[
            "-message",
            "-category",
            "-errorid",
            "-targetobject",
            "-recommendedaction",
        ],
        policy: FlagPolicy::Permissive,
    },
    CmdletSpec {
        kind: BuiltinKind::WriteVerbose,
        name: "Write-Verbose",
        module: UTILITY,
        aliases: &[],
        switches: &[],
        values: &["-message"],
        policy: FlagPolicy::Permissive,
    },
    CmdletSpec {
        kind: BuiltinKind::WriteDebug,
        name: "Write-Debug",
        module: UTILITY,
        aliases: &[],
        switches: &[],
        values: &["-message"],
        policy: FlagPolicy::Permissive,
    },
    CmdletSpec {
        kind: BuiltinKind::WriteInformation,
        name: "Write-Information",
        module: UTILITY,
        aliases: &[],
        switches: &[],
        values: &["-messagedata", "-tags"],
        policy: FlagPolicy::Permissive,
    },
    CmdletSpec {
        kind: BuiltinKind::OutNull,
        name: "Out-Null",
        module: CORE,
        aliases: &[],
        switches: &[],
        values: &[],
        policy: FlagPolicy::NoArgs,
    },
    CmdletSpec {
        kind: BuiltinKind::OutString,
        name: "Out-String",
        module: UTILITY,
        aliases: &[],
        switches: &["-stream"],
        values: &[],
        policy: FlagPolicy::ScanAll,
    },
    CmdletSpec {
        kind: BuiltinKind::ClearHost,
        name: "Clear-Host",
        module: CORE,
        aliases: &["cls", "clear"],
        switches: &[],
        values: &[],
        policy: FlagPolicy::NoArgs,
    },
    CmdletSpec {
        kind: BuiltinKind::JoinString,
        name: "Join-String",
        module: UTILITY,
        aliases: &[],
        switches: &["-singlequote", "-doublequote"],
        values: &["-separator", "-property", "-outputprefix", "-outputsuffix"],
        policy: FlagPolicy::Strict,
    },
    CmdletSpec {
        kind: BuiltinKind::RefreshEnv,
        name: "refreshenv",
        module: PWSH_RS,
        aliases: &["update-environment"],
        switches: &["-quiet", "-q"],
        values: &[],
        policy: FlagPolicy::SwitchesOnly,
    },
    CmdletSpec {
        kind: BuiltinKind::GetCommand,
        name: "Get-Command",
        module: CORE,
        aliases: &["gcm"],
        switches: &[],
        values: &["-name"],
        policy: FlagPolicy::Strict,
    },
    CmdletSpec {
        kind: BuiltinKind::GetAlias,
        name: "Get-Alias",
        module: UTILITY,
        aliases: &["gal"],
        switches: &[],
        values: &["-name"],
        policy: FlagPolicy::Strict,
    },
    CmdletSpec {
        kind: BuiltinKind::NewGuid,
        name: "New-Guid",
        module: UTILITY,
        aliases: &[],
        switches: &[],
        values: &[],
        policy: FlagPolicy::NoArgs,
    },
    CmdletSpec {
        kind: BuiltinKind::InvokeExpression,
        name: "Invoke-Expression",
        module: UTILITY,
        aliases: &["iex"],
        switches: &[],
        values: &["-command"],
        policy: FlagPolicy::Strict,
    },
    CmdletSpec {
        kind: BuiltinKind::SetStrictMode,
        name: "Set-StrictMode",
        module: CORE,
        aliases: &[],
        switches: &["-off"],
        values: &["-version"],
        policy: FlagPolicy::Strict,
    },
    // --- Content ---
    CmdletSpec {
        kind: BuiltinKind::GetContent,
        name: "Get-Content",
        module: MANAGEMENT,
        aliases: &["cat", "gc", "type"],
        switches: &["-raw", "-asbytestream"],
        values: &[
            "-path",
            "-literalpath",
            "-totalcount",
            "-head",
            "-first",
            "-tail",
            "-last",
            "-encoding",
        ],
        policy: FlagPolicy::Strict,
    },
    CmdletSpec {
        kind: BuiltinKind::SetContent,
        name: "Set-Content",
        module: MANAGEMENT,
        aliases: &["sc"],
        switches: &["-nonewline"],
        values: &["-path", "-literalpath", "-value", "-encoding"],
        policy: FlagPolicy::Strict,
    },
    CmdletSpec {
        kind: BuiltinKind::AddContent,
        name: "Add-Content",
        module: MANAGEMENT,
        aliases: &["ac"],
        switches: &["-nonewline"],
        values: &["-path", "-literalpath", "-value", "-encoding"],
        policy: FlagPolicy::Strict,
    },
    CmdletSpec {
        kind: BuiltinKind::ClearContent,
        name: "Clear-Content",
        module: MANAGEMENT,
        aliases: &["clc"],
        switches: &["-force"],
        values: &["-path", "-literalpath"],
        policy: FlagPolicy::Strict,
    },
    CmdletSpec {
        kind: BuiltinKind::OutFile,
        name: "Out-File",
        module: UTILITY,
        aliases: &[],
        switches: &["-append", "-noclobber", "-nonewline", "-force"],
        values: &[
            "-filepath",
            "-path",
            "-literalpath",
            "-encoding",
            "-inputobject",
            "-width",
        ],
        policy: FlagPolicy::StrictPrefix,
    },
    // --- Location & Filesystem ---
    CmdletSpec {
        kind: BuiltinKind::GetLocation,
        name: "Get-Location",
        module: MANAGEMENT,
        aliases: &["pwd", "gl"],
        switches: &[],
        values: &[],
        policy: FlagPolicy::NoArgs,
    },
    CmdletSpec {
        kind: BuiltinKind::SetLocation,
        name: "Set-Location",
        module: MANAGEMENT,
        aliases: &["cd", "chdir", "sl"],
        switches: &[],
        values: &["-path", "-literalpath"],
        policy: FlagPolicy::PathOnly,
    },
    CmdletSpec {
        kind: BuiltinKind::PushLocation,
        name: "Push-Location",
        module: MANAGEMENT,
        aliases: &["pushd"],
        switches: &[],
        values: &["-path", "-literalpath"],
        policy: FlagPolicy::PathOnly,
    },
    CmdletSpec {
        kind: BuiltinKind::PopLocation,
        name: "Pop-Location",
        module: MANAGEMENT,
        aliases: &["popd"],
        switches: &[],
        values: &[],
        policy: FlagPolicy::NoArgs,
    },
    CmdletSpec {
        kind: BuiltinKind::TestPath,
        name: "Test-Path",
        module: MANAGEMENT,
        aliases: &[],
        switches: &[],
        values: &["-path", "-literalpath", "-pathtype"],
        policy: FlagPolicy::Strict,
    },
    CmdletSpec {
        kind: BuiltinKind::JoinPath,
        name: "Join-Path",
        module: MANAGEMENT,
        aliases: &[],
        switches: &[],
        values: &["-path", "-childpath", "-additionalchildpath"],
        policy: FlagPolicy::Strict,
    },
    CmdletSpec {
        kind: BuiltinKind::SplitPath,
        name: "Split-Path",
        module: MANAGEMENT,
        aliases: &[],
        switches: &[
            "-parent",
            "-leaf",
            "-leafbase",
            "-extension",
            "-noqualifier",
        ],
        values: &["-path", "-literalpath"],
        policy: FlagPolicy::Strict,
    },
    CmdletSpec {
        kind: BuiltinKind::ResolvePath,
        name: "Resolve-Path",
        module: MANAGEMENT,
        aliases: &["rvpa"],
        switches: &["-relative", "-force"],
        values: &["-path", "-literalpath", "-relativebasepath"],
        policy: FlagPolicy::Strict,
    },
    CmdletSpec {
        kind: BuiltinKind::GetChildItem,
        name: "Get-ChildItem",
        module: MANAGEMENT,
        aliases: &["ls", "dir", "gci"],
        switches: &[
            "-name",
            "-recurse",
            "-file",
            "-directory",
            "-force",
            "-hidden",
        ],
        values: &[
            "-path",
            "-literalpath",
            "-filter",
            "-include",
            "-exclude",
            "-depth",
            "-attributes",
        ],
        policy: FlagPolicy::StrictPrefix,
    },
    CmdletSpec {
        kind: BuiltinKind::GetItem,
        name: "Get-Item",
        module: MANAGEMENT,
        aliases: &["gi"],
        switches: &["-force"],
        values: &["-path", "-literalpath"],
        policy: FlagPolicy::Strict,
    },
    CmdletSpec {
        kind: BuiltinKind::NewItem,
        name: "New-Item",
        module: MANAGEMENT,
        aliases: &["ni", "mkdir", "md"],
        switches: &["-force"],
        values: &["-path", "-name", "-itemtype", "-type", "-value"],
        policy: FlagPolicy::StrictRequireArgsUnlessAlias(&["mkdir", "md"]),
    },
    CmdletSpec {
        kind: BuiltinKind::RemoveItem,
        name: "Remove-Item",
        module: MANAGEMENT,
        aliases: &["rm", "ri", "del", "erase", "rd", "rmdir"],
        switches: &["-recurse", "-force"],
        values: &["-path", "-literalpath"],
        policy: FlagPolicy::Strict,
    },
    CmdletSpec {
        kind: BuiltinKind::CopyItem,
        name: "Copy-Item",
        module: MANAGEMENT,
        aliases: &["cp", "cpi", "copy"],
        switches: &["-recurse", "-force"],
        values: &["-path", "-literalpath", "-destination"],
        policy: FlagPolicy::Strict,
    },
    CmdletSpec {
        kind: BuiltinKind::MoveItem,
        name: "Move-Item",
        module: MANAGEMENT,
        aliases: &["mv", "mi", "move"],
        switches: &["-force"],
        values: &["-path", "-literalpath", "-destination"],
        policy: FlagPolicy::Strict,
    },
    CmdletSpec {
        kind: BuiltinKind::RenameItem,
        name: "Rename-Item",
        module: MANAGEMENT,
        aliases: &["rni", "ren"],
        switches: &["-force"],
        values: &["-path", "-literalpath", "-newname"],
        policy: FlagPolicy::Strict,
    },
    // --- Search ---
    CmdletSpec {
        kind: BuiltinKind::SelectString,
        name: "Select-String",
        module: UTILITY,
        aliases: &["sls"],
        switches: &[
            "-casesensitive",
            "-simplematch",
            "-list",
            "-quiet",
            "-notmatch",
        ],
        values: &["-pattern", "-path", "-literalpath", "-context"],
        policy: FlagPolicy::Strict,
    },
    // --- Pipeline ---
    CmdletSpec {
        kind: BuiltinKind::WhereObject,
        name: "Where-Object",
        module: CORE,
        aliases: &["where", "?"],
        switches: &[
            "-eq",
            "-ceq",
            "-ieq",
            "-ne",
            "-cne",
            "-ine",
            "-gt",
            "-cgt",
            "-ge",
            "-cge",
            "-lt",
            "-clt",
            "-le",
            "-cle",
            "-like",
            "-clike",
            "-notlike",
            "-cnotlike",
            "-match",
            "-cmatch",
            "-notmatch",
            "-cnotmatch",
            "-in",
            "-cin",
            "-notin",
            "-cnotin",
            "-contains",
            "-ccontains",
            "-notcontains",
            "-cnotcontains",
        ],
        values: &["-filterscript", "-property", "-value"],
        policy: FlagPolicy::ScanAll,
    },
    CmdletSpec {
        kind: BuiltinKind::ForEachObject,
        name: "ForEach-Object",
        module: CORE,
        aliases: &["foreach", "%"],
        switches: &[],
        values: &[
            "-process",
            "-begin",
            "-end",
            "-membername",
            "-parallel",
            "-throttlelimit",
        ],
        policy: FlagPolicy::ScanAll,
    },
    CmdletSpec {
        kind: BuiltinKind::SelectObject,
        name: "Select-Object",
        module: UTILITY,
        aliases: &["select"],
        switches: &["-unique"],
        values: &[
            "-first",
            "-last",
            "-skip",
            "-skiplast",
            "-property",
            "-expandproperty",
        ],
        policy: FlagPolicy::Strict,
    },
    CmdletSpec {
        kind: BuiltinKind::SortObject,
        name: "Sort-Object",
        module: UTILITY,
        aliases: &["sort"],
        switches: &["-descending", "-unique", "-casesensitive"],
        values: &["-property"],
        policy: FlagPolicy::Strict,
    },
    CmdletSpec {
        kind: BuiltinKind::MeasureObject,
        name: "Measure-Object",
        module: UTILITY,
        aliases: &["measure"],
        switches: &[
            "-sum",
            "-average",
            "-maximum",
            "-minimum",
            "-line",
            "-word",
            "-character",
        ],
        values: &["-property"],
        policy: FlagPolicy::Strict,
    },
    // --- JSON ---
    CmdletSpec {
        kind: BuiltinKind::ConvertFromJson,
        name: "ConvertFrom-Json",
        module: UTILITY,
        aliases: &[],
        switches: &["-noenumerate", "-ashashtable"],
        values: &["-inputobject", "-depth"],
        policy: FlagPolicy::Strict,
    },
    CmdletSpec {
        kind: BuiltinKind::ConvertToJson,
        name: "ConvertTo-Json",
        module: UTILITY,
        aliases: &[],
        switches: &["-compress", "-asarray"],
        values: &["-depth", "-inputobject"],
        policy: FlagPolicy::Strict,
    },
    // --- Utility & Data ---
    CmdletSpec {
        kind: BuiltinKind::GetDate,
        name: "Get-Date",
        module: UTILITY,
        aliases: &[],
        switches: &["-asutc"],
        values: &[
            "-date",
            "-year",
            "-month",
            "-day",
            "-hour",
            "-minute",
            "-second",
            "-millisecond",
            "-format",
            "-uformat",
            "-unixtimeseconds",
        ],
        policy: FlagPolicy::Strict,
    },
    CmdletSpec {
        kind: BuiltinKind::GetFileHash,
        name: "Get-FileHash",
        module: UTILITY,
        aliases: &[],
        switches: &[],
        values: &["-path", "-literalpath", "-algorithm"],
        policy: FlagPolicy::Strict,
    },
    CmdletSpec {
        kind: BuiltinKind::StartSleep,
        name: "Start-Sleep",
        module: UTILITY,
        aliases: &["sleep"],
        switches: &[],
        values: &["-seconds", "-s", "-milliseconds", "-m"],
        policy: FlagPolicy::Strict,
    },
    CmdletSpec {
        kind: BuiltinKind::MeasureCommand,
        name: "Measure-Command",
        module: UTILITY,
        aliases: &[],
        switches: &[],
        values: &["-expression"],
        policy: FlagPolicy::ScanAll,
    },
    CmdletSpec {
        kind: BuiltinKind::ConvertFromCsv,
        name: "ConvertFrom-Csv",
        module: UTILITY,
        aliases: &[],
        switches: &[],
        values: &["-delimiter", "-header", "-inputobject"],
        policy: FlagPolicy::Strict,
    },
    CmdletSpec {
        kind: BuiltinKind::ConvertToCsv,
        name: "ConvertTo-Csv",
        module: UTILITY,
        aliases: &[],
        switches: &["-notypeinformation"],
        values: &["-delimiter", "-usequotes", "-inputobject"],
        policy: FlagPolicy::Strict,
    },
    CmdletSpec {
        kind: BuiltinKind::GroupObject,
        name: "Group-Object",
        module: UTILITY,
        aliases: &["group"],
        switches: &["-noelement", "-ashashtable", "-casesensitive"],
        values: &["-property"],
        policy: FlagPolicy::Strict,
    },
    CmdletSpec {
        kind: BuiltinKind::TeeObject,
        name: "Tee-Object",
        module: UTILITY,
        aliases: &["tee"],
        switches: &["-append"],
        values: &["-filepath", "-literalpath", "-variable"],
        policy: FlagPolicy::Strict,
    },
    // --- System & Network ---
    CmdletSpec {
        kind: BuiltinKind::GetProcess,
        name: "Get-Process",
        module: MANAGEMENT,
        aliases: &["ps", "gps"],
        switches: &[],
        values: &["-name", "-id"],
        policy: FlagPolicy::Strict,
    },
    CmdletSpec {
        kind: BuiltinKind::StopProcess,
        name: "Stop-Process",
        module: MANAGEMENT,
        aliases: &["kill", "spps"],
        switches: &["-force", "-passthru"],
        values: &["-id", "-name", "-inputobject"],
        policy: FlagPolicy::Strict,
    },
    CmdletSpec {
        kind: BuiltinKind::GetNetTcpConnection,
        name: "Get-NetTCPConnection",
        module: NET_TCPIP,
        aliases: &[],
        switches: &[],
        values: &[
            "-localaddress",
            "-localport",
            "-remoteaddress",
            "-remoteport",
            "-state",
            "-owningprocess",
        ],
        policy: FlagPolicy::Strict,
    },
    CmdletSpec {
        kind: BuiltinKind::StartProcess,
        name: "Start-Process",
        module: MANAGEMENT,
        aliases: &["start", "saps"],
        switches: &["-wait", "-passthru", "-nonewwindow"],
        values: &[
            "-filepath",
            "-path",
            "-argumentlist",
            "-args",
            "-workingdirectory",
            "-windowstyle",
            "-redirectstandardoutput",
            "-redirectstandarderror",
            "-redirectstandardinput",
        ],
        policy: FlagPolicy::Strict,
    },
    CmdletSpec {
        kind: BuiltinKind::TestNetConnection,
        name: "Test-NetConnection",
        module: NET_TCPIP,
        aliases: &["tnc"],
        switches: &[],
        values: &["-computername", "-port", "-informationlevel", "-commonport"],
        policy: FlagPolicy::Strict,
    },
    CmdletSpec {
        kind: BuiltinKind::ResolveDnsName,
        name: "Resolve-DnsName",
        module: DNS_CLIENT,
        aliases: &[],
        switches: &["-dnsonly", "-quicktimeout", "-nocache"],
        values: &["-name", "-type", "-server"],
        policy: FlagPolicy::Strict,
    },
    CmdletSpec {
        kind: BuiltinKind::GetPSDrive,
        name: "Get-PSDrive",
        module: MANAGEMENT,
        aliases: &["gdr"],
        switches: &[],
        values: &["-name", "-psprovider", "-scope"],
        policy: FlagPolicy::Strict,
    },
    CmdletSpec {
        kind: BuiltinKind::GetCimInstance,
        name: "Get-CimInstance",
        module: CIM,
        aliases: &["gcim"],
        switches: &[],
        values: &["-classname", "-class", "-filter", "-property", "-namespace"],
        policy: FlagPolicy::Strict,
    },
    // --- Web (no curl/wget aliases per PS 7 rules) ---
    CmdletSpec {
        kind: BuiltinKind::InvokeRestMethod,
        name: "Invoke-RestMethod",
        module: UTILITY,
        aliases: &["irm"],
        switches: &[
            "-skipcertificatecheck",
            "-skiphttperrorcheck",
            "-usebasicparsing",
            "-passthru",
            "-noproxy",
        ],
        values: &[
            "-uri",
            "-method",
            "-headers",
            "-body",
            "-contenttype",
            "-useragent",
            "-outfile",
            "-infile",
            "-timeoutsec",
            "-maximumredirection",
            "-proxy",
            "-authentication",
            "-token",
        ],
        policy: FlagPolicy::Strict,
    },
    CmdletSpec {
        kind: BuiltinKind::InvokeWebRequest,
        name: "Invoke-WebRequest",
        module: UTILITY,
        aliases: &["iwr"],
        switches: &[
            "-skipcertificatecheck",
            "-skiphttperrorcheck",
            "-usebasicparsing",
            "-passthru",
            "-noproxy",
        ],
        values: &[
            "-uri",
            "-method",
            "-headers",
            "-body",
            "-contenttype",
            "-useragent",
            "-outfile",
            "-infile",
            "-timeoutsec",
            "-maximumredirection",
            "-proxy",
            "-authentication",
            "-token",
        ],
        policy: FlagPolicy::Strict,
    },
    // --- Clipboard ---
    CmdletSpec {
        kind: BuiltinKind::GetClipboard,
        name: "Get-Clipboard",
        module: MANAGEMENT,
        aliases: &["gcb"],
        switches: &["-raw"],
        values: &["-format"],
        policy: FlagPolicy::Strict,
    },
    CmdletSpec {
        kind: BuiltinKind::SetClipboard,
        name: "Set-Clipboard",
        module: MANAGEMENT,
        aliases: &["scb"],
        switches: &["-append", "-passthru"],
        values: &["-value"],
        policy: FlagPolicy::Strict,
    },
    // --- Archive ---
    CmdletSpec {
        kind: BuiltinKind::CompressArchive,
        name: "Compress-Archive",
        module: ARCHIVE,
        aliases: &[],
        switches: &["-force", "-update", "-passthru"],
        values: &[
            "-path",
            "-literalpath",
            "-destinationpath",
            "-compressionlevel",
        ],
        policy: FlagPolicy::Strict,
    },
    CmdletSpec {
        kind: BuiltinKind::ExpandArchive,
        name: "Expand-Archive",
        module: ARCHIVE,
        aliases: &[],
        switches: &["-force", "-passthru"],
        values: &["-path", "-literalpath", "-destinationpath"],
        policy: FlagPolicy::Strict,
    },
    // --- Formatting, Reflection & Comparison ---
    CmdletSpec {
        kind: BuiltinKind::FormatTable,
        name: "Format-Table",
        module: UTILITY,
        aliases: &["ft"],
        switches: &[
            "-autosize",
            "-wrap",
            "-hidetableheaders",
            "-force",
            "-expand",
        ],
        values: &["-property", "-inputobject", "-groupby", "-view"],
        policy: FlagPolicy::StrictPrefix,
    },
    CmdletSpec {
        kind: BuiltinKind::FormatList,
        name: "Format-List",
        module: UTILITY,
        aliases: &["fl"],
        switches: &["-force"],
        values: &["-property", "-inputobject", "-groupby", "-view", "-expand"],
        policy: FlagPolicy::StrictPrefix,
    },
    CmdletSpec {
        kind: BuiltinKind::GetMember,
        name: "Get-Member",
        module: UTILITY,
        aliases: &["gm"],
        switches: &["-static", "-force"],
        values: &["-inputobject", "-name", "-membertype", "-view"],
        policy: FlagPolicy::StrictPrefix,
    },
    CmdletSpec {
        kind: BuiltinKind::CompareObject,
        name: "Compare-Object",
        module: UTILITY,
        aliases: &["diff", "compare"],
        switches: &[
            "-includeequal",
            "-excludedifferent",
            "-casesensitive",
            "-passthru",
        ],
        values: &[
            "-referenceobject",
            "-differenceobject",
            "-property",
            "-syncwindow",
            "-culture",
        ],
        policy: FlagPolicy::StrictPrefix,
    },
    CmdletSpec {
        kind: BuiltinKind::GetUnique,
        name: "Get-Unique",
        module: UTILITY,
        aliases: &["gu"],
        switches: &["-asstring", "-ontype", "-casesensitive"],
        values: &["-inputobject"],
        policy: FlagPolicy::StrictPrefix,
    },
    // --- Variables & New-Object ---
    CmdletSpec {
        kind: BuiltinKind::GetVariable,
        name: "Get-Variable",
        module: UTILITY,
        aliases: &["gv"],
        switches: &["-valueonly"],
        values: &["-name", "-scope", "-include", "-exclude"],
        policy: FlagPolicy::Permissive,
    },
    CmdletSpec {
        kind: BuiltinKind::SetVariable,
        name: "Set-Variable",
        module: UTILITY,
        aliases: &["sv"],
        switches: &["-passthru", "-force"],
        values: &["-name", "-value", "-scope", "-option", "-description"],
        policy: FlagPolicy::Permissive,
    },
    CmdletSpec {
        kind: BuiltinKind::RemoveVariable,
        name: "Remove-Variable",
        module: UTILITY,
        aliases: &["rv"],
        switches: &["-force"],
        values: &["-name", "-scope", "-include", "-exclude"],
        policy: FlagPolicy::Permissive,
    },
    CmdletSpec {
        kind: BuiltinKind::ClearVariable,
        name: "Clear-Variable",
        module: UTILITY,
        aliases: &["clv"],
        switches: &["-force", "-passthru"],
        values: &["-name", "-scope", "-include", "-exclude"],
        policy: FlagPolicy::Permissive,
    },
    CmdletSpec {
        kind: BuiltinKind::NewObject,
        name: "New-Object",
        module: UTILITY,
        aliases: &[],
        switches: &[],
        values: &["-typename", "-argumentlist", "-property", "-comobject"],
        policy: FlagPolicy::Permissive,
    },
    // --- Registry / ItemProperty ---
    CmdletSpec {
        kind: BuiltinKind::GetItemProperty,
        name: "Get-ItemProperty",
        module: MANAGEMENT,
        aliases: &["gp"],
        switches: &[],
        values: &["-path", "-literalpath", "-name", "-include", "-exclude"],
        policy: FlagPolicy::StrictPrefix,
    },
    CmdletSpec {
        kind: BuiltinKind::GetItemPropertyValue,
        name: "Get-ItemPropertyValue",
        module: MANAGEMENT,
        aliases: &["gpv"],
        switches: &[],
        values: &["-path", "-literalpath", "-name", "-include", "-exclude"],
        policy: FlagPolicy::StrictPrefix,
    },
    CmdletSpec {
        kind: BuiltinKind::SetItem,
        name: "Set-Item",
        module: MANAGEMENT,
        aliases: &["si"],
        switches: &["-force", "-passthru"],
        values: &["-path", "-literalpath", "-value", "-type"],
        policy: FlagPolicy::Strict,
    },
    CmdletSpec {
        kind: BuiltinKind::SetItemProperty,
        name: "Set-ItemProperty",
        module: MANAGEMENT,
        aliases: &["sp"],
        switches: &["-force", "-passthru"],
        values: &[
            "-path",
            "-literalpath",
            "-name",
            "-value",
            "-type",
            "-propertytype",
        ],
        policy: FlagPolicy::Strict,
    },
    CmdletSpec {
        kind: BuiltinKind::NewItemProperty,
        name: "New-ItemProperty",
        module: MANAGEMENT,
        aliases: &[],
        switches: &["-force", "-passthru"],
        values: &[
            "-path",
            "-literalpath",
            "-name",
            "-value",
            "-propertytype",
            "-type",
        ],
        policy: FlagPolicy::Strict,
    },
    CmdletSpec {
        kind: BuiltinKind::RemoveItemProperty,
        name: "Remove-ItemProperty",
        module: MANAGEMENT,
        aliases: &["rp"],
        switches: &["-force"],
        values: &["-path", "-literalpath", "-name"],
        policy: FlagPolicy::Strict,
    },
    CmdletSpec {
        kind: BuiltinKind::GetService,
        name: "Get-Service",
        module: MANAGEMENT,
        aliases: &["gsv"],
        switches: &[],
        values: &["-name", "-displayname"],
        policy: FlagPolicy::Strict,
    },
    CmdletSpec {
        kind: BuiltinKind::StartService,
        name: "Start-Service",
        module: MANAGEMENT,
        aliases: &["sasv"],
        switches: &["-passthru"],
        values: &["-name", "-displayname"],
        policy: FlagPolicy::Strict,
    },
    CmdletSpec {
        kind: BuiltinKind::StopService,
        name: "Stop-Service",
        module: MANAGEMENT,
        aliases: &["spsv"],
        switches: &["-force", "-passthru"],
        values: &["-name", "-displayname"],
        policy: FlagPolicy::Strict,
    },
    CmdletSpec {
        kind: BuiltinKind::RestartService,
        name: "Restart-Service",
        module: MANAGEMENT,
        aliases: &[],
        switches: &["-force", "-passthru"],
        values: &["-name", "-displayname"],
        policy: FlagPolicy::Strict,
    },
    // --- Everyday script cmdlets ---
    CmdletSpec {
        kind: BuiltinKind::ImportCsv,
        name: "Import-Csv",
        module: UTILITY,
        aliases: &[],
        switches: &[],
        values: &[
            "-path",
            "-literalpath",
            "-delimiter",
            "-header",
            "-encoding",
        ],
        policy: FlagPolicy::Strict,
    },
    CmdletSpec {
        kind: BuiltinKind::ExportCsv,
        name: "Export-Csv",
        module: UTILITY,
        aliases: &["epcsv"],
        switches: &["-notypeinformation", "-append", "-force", "-noclobber"],
        values: &[
            "-path",
            "-literalpath",
            "-delimiter",
            "-usequotes",
            "-encoding",
            "-inputobject",
        ],
        policy: FlagPolicy::Strict,
    },
    CmdletSpec {
        kind: BuiltinKind::GetRandom,
        name: "Get-Random",
        module: UTILITY,
        aliases: &[],
        switches: &[],
        values: &["-minimum", "-maximum", "-inputobject", "-count", "-setseed"],
        policy: FlagPolicy::Strict,
    },
    CmdletSpec {
        kind: BuiltinKind::TestJson,
        name: "Test-Json",
        module: UTILITY,
        aliases: &[],
        switches: &[],
        values: &["-json"],
        policy: FlagPolicy::Strict,
    },
    CmdletSpec {
        kind: BuiltinKind::NewTemporaryFile,
        name: "New-TemporaryFile",
        module: UTILITY,
        aliases: &[],
        switches: &[],
        values: &[],
        policy: FlagPolicy::NoArgs,
    },
    CmdletSpec {
        kind: BuiltinKind::NewTimeSpan,
        name: "New-TimeSpan",
        module: UTILITY,
        aliases: &[],
        switches: &[],
        values: &[
            "-days",
            "-hours",
            "-minutes",
            "-seconds",
            "-milliseconds",
            "-start",
            "-end",
        ],
        policy: FlagPolicy::Strict,
    },
    CmdletSpec {
        kind: BuiltinKind::ConvertPath,
        name: "Convert-Path",
        module: MANAGEMENT,
        aliases: &["cvpa"],
        switches: &[],
        values: &["-path", "-literalpath"],
        policy: FlagPolicy::Strict,
    },
    CmdletSpec {
        kind: BuiltinKind::WaitProcess,
        name: "Wait-Process",
        module: MANAGEMENT,
        aliases: &[],
        switches: &[],
        values: &["-id", "-name", "-timeout"],
        policy: FlagPolicy::Strict,
    },
    CmdletSpec {
        kind: BuiltinKind::SetAlias,
        name: "Set-Alias",
        module: UTILITY,
        aliases: &["sal"],
        switches: &["-force", "-passthru"],
        values: &["-name", "-value", "-scope", "-option", "-description"],
        policy: FlagPolicy::Permissive,
    },
    CmdletSpec {
        kind: BuiltinKind::NewAlias,
        name: "New-Alias",
        module: UTILITY,
        aliases: &["nal"],
        switches: &["-force", "-passthru"],
        values: &["-name", "-value", "-scope", "-option", "-description"],
        policy: FlagPolicy::Permissive,
    },
    CmdletSpec {
        kind: BuiltinKind::RemoveAlias,
        name: "Remove-Alias",
        module: UTILITY,
        aliases: &[],
        switches: &["-force"],
        values: &["-name", "-scope"],
        policy: FlagPolicy::Permissive,
    },
];

fn lookup_map() -> &'static HashMap<String, &'static CmdletSpec> {
    static MAP: OnceLock<HashMap<String, &'static CmdletSpec>> = OnceLock::new();
    MAP.get_or_init(|| {
        let mut m = HashMap::with_capacity(CMDLET_SPECS.len() * 3);
        for spec in CMDLET_SPECS {
            m.insert(spec.name.to_ascii_lowercase(), spec);
            for alias in spec.aliases {
                m.insert((*alias).to_ascii_lowercase(), spec);
            }
        }
        m
    })
}

pub fn resolve_spec(name: &str) -> Option<&'static CmdletSpec> {
    lookup_map().get(&name.to_ascii_lowercase()).copied()
}

pub fn spec_for(kind: BuiltinKind) -> &'static CmdletSpec {
    CMDLET_SPECS
        .iter()
        .find(|s| s.kind == kind)
        .expect("every BuiltinKind must have a CmdletSpec entry in CMDLET_SPECS")
}

/// All `(alias, canonical_name)` pairs sorted alphabetically by alias.
pub fn all_aliases() -> Vec<(&'static str, &'static str)> {
    let mut out = Vec::new();
    for spec in CMDLET_SPECS {
        for &alias in spec.aliases {
            out.push((alias, spec.name));
        }
    }
    out.sort_unstable_by_key(|(a, _)| *a);
    out
}

impl CmdletSpec {
    pub fn validate_raw_args(
        &self,
        invoker_name: &str,
        raw_args: &[Option<String>],
    ) -> Result<(), String> {
        match self.policy {
            FlagPolicy::Permissive => Ok(()),
            FlagPolicy::NoArgs => {
                if !raw_args.is_empty() {
                    return Err(format!("{} with parameters", self.name));
                }
                Ok(())
            }
            FlagPolicy::PathOnly => {
                if raw_args.len() > 1 {
                    let first_is_path = raw_args
                        .first()
                        .and_then(|o| o.as_deref())
                        .is_some_and(|s| is_param(s, self.values));
                    if raw_args.len() == 2 && first_is_path {
                        return Ok(());
                    }
                    return Err(format!("{} with flags/multiple args", self.name));
                }
                if let Some(Some(a)) = raw_args.first()
                    && a.starts_with('-')
                {
                    return Err(format!("{} parameter '{}'", self.name, a));
                }
                Ok(())
            }
            FlagPolicy::SwitchesOnly => {
                for a in raw_args.iter().flatten() {
                    if !is_param(a, self.switches) {
                        return Err(format!("{} parameter '{}'", self.name, a));
                    }
                }
                Ok(())
            }
            FlagPolicy::ScanAll => {
                for a in raw_args.iter().flatten() {
                    if a.starts_with('-')
                        && !is_param(a, self.switches)
                        && !is_param(a, self.values)
                    {
                        return Err(format!("{} parameter '{}'", self.name, a));
                    }
                }
                Ok(())
            }
            FlagPolicy::AlphaStrict => {
                let mut i = 0;
                while i < raw_args.len() {
                    if let Some(a) = raw_args.get(i).and_then(|o| o.as_ref())
                        && a.starts_with('-')
                    {
                        if is_param(a, self.switches) {
                            i += 1;
                            continue;
                        }
                        if is_param(a, self.values) {
                            i += 2;
                            continue;
                        }
                        if a.chars().nth(1).is_some_and(|c| c.is_ascii_alphabetic()) {
                            return Err(format!("{} parameter '{}'", self.name, a));
                        }
                    }
                    i += 1;
                }
                Ok(())
            }
            FlagPolicy::Strict => self.validate_strict(raw_args, false),
            FlagPolicy::StrictPrefix => self.validate_strict(raw_args, true),
            FlagPolicy::StrictRequireArgsUnlessAlias(exempt) => {
                self.validate_strict(raw_args, false)?;
                let is_exempt = exempt
                    .iter()
                    .any(|al| invoker_name.eq_ignore_ascii_case(al));
                if !is_exempt && raw_args.is_empty() {
                    return Err(format!("{} without args", self.name));
                }
                Ok(())
            }
        }
    }

    fn validate_strict(
        &self,
        raw_args: &[Option<String>],
        allow_prefix: bool,
    ) -> Result<(), String> {
        let mut i = 0;
        while i < raw_args.len() {
            if let Some(a) = raw_args.get(i).and_then(|o| o.as_ref())
                && a.starts_with('-')
            {
                let matched_switch = if allow_prefix {
                    resolve_flag(a, self.switches).is_some()
                } else {
                    is_param(a, self.switches)
                };
                if matched_switch {
                    i += 1;
                    continue;
                }
                let matched_value = if allow_prefix {
                    resolve_flag(a, self.values).is_some()
                } else {
                    is_param(a, self.values)
                };
                if matched_value {
                    i += 2;
                    continue;
                }
                if allow_prefix {
                    // Preserve disambiguation if a prefix uniquely matches either group
                    let all_params: Vec<&str> = self
                        .switches
                        .iter()
                        .chain(self.values.iter())
                        .copied()
                        .collect();
                    if let Some(resolved) = resolve_flag(a, &all_params) {
                        if self.switches.contains(&resolved) {
                            i += 1;
                        } else {
                            i += 2;
                        }
                        continue;
                    }
                }
                return Err(format!("{} parameter '{}'", self.name, a));
            }
            i += 1;
        }
        Ok(())
    }
}

pub fn format_inventory_tsv() -> String {
    let mut out = String::from("name\tmodule\taliases\tswitches\tvalues\tpolicy\n");
    for spec in CMDLET_SPECS {
        let policy = match spec.policy {
            FlagPolicy::Strict => "strict",
            FlagPolicy::StrictPrefix => "strict_prefix",
            FlagPolicy::ScanAll => "scan_all",
            FlagPolicy::AlphaStrict => "alpha_strict",
            FlagPolicy::Permissive => "permissive",
            FlagPolicy::NoArgs => "no_args",
            FlagPolicy::PathOnly => "path_only",
            FlagPolicy::StrictRequireArgsUnlessAlias(_) => "strict_req_args",
            FlagPolicy::SwitchesOnly => "switches_only",
        };
        out.push_str(&format!(
            "{}\t{}\t{}\t{}\t{}\t{}\n",
            spec.name,
            spec.module,
            spec.aliases.join(","),
            spec.switches.join(","),
            spec.values.join(","),
            policy,
        ));
    }
    out
}

pub fn format_inventory_json() -> String {
    let entries: Vec<_> = CMDLET_SPECS
        .iter()
        .map(|spec| {
            json!({
                "name": spec.name,
                "module": spec.module,
                "aliases": spec.aliases,
                "switches": spec.switches,
                "values": spec.values,
            })
        })
        .collect();
    serde_json::to_string_pretty(&entries).unwrap_or_else(|_| "[]".to_string())
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    #[test]
    fn cmdlet_specs_have_no_duplicate_names_or_aliases() {
        let mut seen = HashSet::new();
        for spec in CMDLET_SPECS {
            assert!(
                seen.insert(spec.name.to_ascii_lowercase()),
                "duplicate cmdlet name: {}",
                spec.name
            );
            for alias in spec.aliases {
                assert!(
                    seen.insert(alias.to_ascii_lowercase()),
                    "duplicate alias '{}' on {}",
                    alias,
                    spec.name
                );
            }
        }
    }

    #[test]
    fn spec_count_matches_builtin_kinds() {
        let mut kinds = HashSet::new();
        for spec in CMDLET_SPECS {
            assert!(
                kinds.insert(format!("{:?}", spec.kind)),
                "duplicate BuiltinKind: {:?}",
                spec.kind
            );
        }
        assert_eq!(kinds.len(), CMDLET_SPECS.len());
    }
}
