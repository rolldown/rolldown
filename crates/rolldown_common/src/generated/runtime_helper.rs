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
    const ShareFactories = 1 << 17;
    const ShareRecords = 1 << 18;
    const Share = 1 << 19;
    const ShareRequire = 1 << 20;
    const ShareExport = 1 << 21;
    const ToBinaryNode = 1 << 22;
    const ToBinary = 1 << 23;
    const RequireEsm = 1 << 24;
    const Require = 1 << 25;
    const EsmStack = 1 << 26;
    const EsmState = 1 << 27;
    const EsmEnd = 1 << 28;
    const EsmFail = 1 << 29;
    const EsmError = 1 << 30;
    const EsmComplete = 1 << 31;
    const EsmOnStack = 1 << 32;
    const EsmDepDone = 1 << 33;
    const EsmSettled = 1 << 34;
    const EsmPrepare = 1 << 35;
    const EsmEvaluateDependency = 1 << 36;
    const EsmGather = 1 << 37;
    const EsmEvaluateRoot = 1 << 38;
    const EsmGatherDynamic = 1 << 39;
    const EsmDefer = 1 << 40;
    const DeferNs = 1 << 41;
    const ToEsmCache = 1 << 42;
    const ToEsmCached = 1 << 43;
    const DeferNsCache = 1 << 44;
    const DeferNsCached = 1 << 45;
    const EsmSync = 1 << 46;
    const CjsRecords = 1 << 47;
    const CjsRecord = 1 << 48;
    const CommonJsShared = 1 << 49;
    const CjsNamespace = 1 << 50;
    const DeferCjs = 1 << 51;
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

pub const RUNTIME_HELPER_NAMES: [&str; 52] = [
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
];

/// The helpers that the runtime module has only when `experimental.importDefer` is on.
pub const RUNTIME_IMPORT_DEFER_HELPER_NAMES: [&str; 26] = [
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
];
