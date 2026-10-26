// The key `/a/ig` is the string `'/a/gi'`, which is not the source text of the regex.
// oxfmt-ignore
exports[/a/ig] = 'regex-write-read';
exports.unread = 'regex-write-unread';
