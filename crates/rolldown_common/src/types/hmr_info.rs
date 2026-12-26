use arcstr::ArcStr;
use rustc_hash::FxHashMap;

use crate::ImportRecordIdx;

#[derive(Debug, Default, Clone)]
pub struct HmrInfo {
  pub module_request_to_import_record_idx: FxHashMap<ArcStr, ImportRecordIdx>,
}
