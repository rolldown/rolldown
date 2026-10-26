exports['/a/gi'] = 'regex-key-read';
// The key `/a/ig` is the string `'/a/gi'`, which is not the source text of the regex.
// oxfmt-ignore
exports.method = () => this[/a/ig];
