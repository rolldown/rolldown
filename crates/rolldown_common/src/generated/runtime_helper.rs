// Auto-generated code, DO NOT EDIT DIRECTLY!
// To edit this generated file you have to edit `tasks/generator/src/generators/runtime_helper.rs`

use bitflags::bitflags;
bitflags! {
  #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
  pub struct RuntimeHelper: u64 {
    const Create = 1 << 0;
    const DefProp = 1 << 1;
    const Name = 1 << 2;
    const GetOwnPropDesc = 1 << 3;
    const GetOwnPropNames = 1 << 4;
    const GetProtoOf = 1 << 5;
    const HasOwnProp = 1 << 6;
    const Esm = 1 << 7;
    const EsmMin = 1 << 8;
    const EsmAsync = 1 << 9;
    const CommonJs = 1 << 10;
    const CommonJsMin = 1 << 11;
    const ExportAll = 1 << 12;
    const CopyProps = 1 << 13;
    const ReExport = 1 << 14;
    const ToEsm = 1 << 15;
    const ToCommonJs = 1 << 16;
    const CjsExport = 1 << 17;
    const ShareFactories = 1 << 18;
    const ShareRecords = 1 << 19;
    const Share = 1 << 20;
    const ShareRequire = 1 << 21;
    const ShareExport = 1 << 22;
    const ToBinaryNode = 1 << 23;
    const ToBinary = 1 << 24;
    const RequireEsm = 1 << 25;
    const Require = 1 << 26;
    const EsmStack = 1 << 27;
    const EsmState = 1 << 28;
    const EsmEnd = 1 << 29;
    const EsmFail = 1 << 30;
    const EsmError = 1 << 31;
    const EsmComplete = 1 << 32;
    const EsmOnStack = 1 << 33;
    const EsmDepDone = 1 << 34;
    const EsmSettled = 1 << 35;
    const EsmPrepare = 1 << 36;
    const EsmCollect = 1 << 37;
    const EsmEvaluateDependency = 1 << 38;
    const EsmGather = 1 << 39;
    const EsmEvaluateRoot = 1 << 40;
    const EsmGatherDynamic = 1 << 41;
    const EsmDefer = 1 << 42;
    const DeferNs = 1 << 43;
    const ToEsmCache = 1 << 44;
    const ToEsmCached = 1 << 45;
    const DeferNsCache = 1 << 46;
    const DeferNsCached = 1 << 47;
    const EsmSync = 1 << 48;
    const CjsRecords = 1 << 49;
    const CjsRecord = 1 << 50;
    const CommonJsShared = 1 << 51;
    const CjsNamespace = 1 << 52;
    const DeferCjs = 1 << 53;
    const EsmRunRequests = 1 << 54;
    const EsmStartRequest = 1 << 55;
    const EsmStart = 1 << 56;
    const EsmWait = 1 << 57;
    const EsmPrepareAsync = 1 << 58;
    const EsmAsyncDependency = 1 << 59;
  }
}

impl RuntimeHelper {
  /// # Use with caution
  /// Only used when there is only one bit is set in the `RuntimeHelper`.
  /// The function is used to get the index of the bit that is set.
  #[inline]
  pub fn bit_index(&self) -> usize {
    self.bits().trailing_zeros() as usize
  }
}
use crate::StmtInfoIdx;

/// The runtime helpers that the statements of a module depend on.
#[derive(Debug, Clone, Default)]
pub struct DependedRuntimeHelperMap(Vec<(RuntimeHelper, StmtInfoIdx)>);

impl DependedRuntimeHelperMap {
  /// Record that `stmt_info_idx` depends on `helper`.
  #[inline]
  pub fn push(&mut self, helper: RuntimeHelper, stmt_info_idx: StmtInfoIdx) {
    self.0.push((helper, stmt_info_idx));
  }

  pub fn iter(&self) -> impl ExactSizeIterator<Item = (RuntimeHelper, StmtInfoIdx)> {
    self.0.iter().copied()
  }
}

pub const RUNTIME_HELPER_NAMES: [&str; 60] = [
  "__create",
  "__defProp",
  "__name",
  "__getOwnPropDesc",
  "__getOwnPropNames",
  "__getProtoOf",
  "__hasOwnProp",
  "__esm",
  "__esmMin",
  "__esmAsync",
  "__commonJS",
  "__commonJSMin",
  "__exportAll",
  "__copyProps",
  "__reExport",
  "__toESM",
  "__toCommonJS",
  "__cjsExport",
  "__share_factories",
  "__share_records",
  "__share",
  "__share_require",
  "__share_export",
  "__toBinaryNode",
  "__toBinary",
  "__requireESM",
  "__require",
  "__esmStack",
  "__esmState",
  "__esmEnd",
  "__esmFail",
  "__esmError",
  "__esmComplete",
  "__esmOnStack",
  "__esmDepDone",
  "__esmSettled",
  "__esmPrepare",
  "__esmCollect",
  "__esmEvaluateDependency",
  "__esmGather",
  "__esmEvaluateRoot",
  "__esmGatherDynamic",
  "__esmDefer",
  "__deferNs",
  "__toESMCache",
  "__toESMCached",
  "__deferNsCache",
  "__deferNsCached",
  "__esmSync",
  "__cjsRecords",
  "__cjsRecord",
  "__commonJSShared",
  "__cjsNamespace",
  "__deferCJS",
  "__esmRunRequests",
  "__esmStartRequest",
  "__esmStart",
  "__esmWait",
  "__esmPrepareAsync",
  "__esmAsyncDependency",
];

/// The helpers that the runtime module has only when `experimental.importDefer` is on.
pub const RUNTIME_IMPORT_DEFER_HELPER_NAMES: [&str; 33] = [
  "__esmStack",
  "__esmState",
  "__esmEnd",
  "__esmFail",
  "__esmError",
  "__esmComplete",
  "__esmOnStack",
  "__esmDepDone",
  "__esmSettled",
  "__esmPrepare",
  "__esmCollect",
  "__esmEvaluateDependency",
  "__esmGather",
  "__esmEvaluateRoot",
  "__esmGatherDynamic",
  "__esmDefer",
  "__deferNs",
  "__toESMCache",
  "__toESMCached",
  "__deferNsCache",
  "__deferNsCached",
  "__esmSync",
  "__cjsRecords",
  "__cjsRecord",
  "__commonJSShared",
  "__cjsNamespace",
  "__deferCJS",
  "__esmRunRequests",
  "__esmStartRequest",
  "__esmStart",
  "__esmWait",
  "__esmPrepareAsync",
  "__esmAsyncDependency",
];
