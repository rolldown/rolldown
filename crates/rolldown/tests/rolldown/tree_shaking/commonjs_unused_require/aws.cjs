exports.S3 = require('./s3.cjs');
exports.STS = require('./sts.cjs');
// A named read of a `require()` result is a side effect under the default
// `propertyReadSideEffects`, so this unread export and `ec2.cjs` stay.
exports.EC2 = require('./ec2.cjs').EC2;
