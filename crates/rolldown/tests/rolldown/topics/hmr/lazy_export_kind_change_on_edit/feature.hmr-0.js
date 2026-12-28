// The require makes note.txt CommonJS. The client still holds the ESM note.txt.
const note = require('./note.txt');

globalThis.__lazy_export_kind_change_on_edit.featureBeforeNoteEdit ??= note;
globalThis.__lazy_export_kind_change_on_edit.feature = note;
