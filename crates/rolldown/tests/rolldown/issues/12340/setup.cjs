const config = require('./config.cjs');
config.apiUrl = 'https://api.example.com';
config.debug = true;

const forwarded = require('./barrel.cjs');
forwarded.apiUrl = 'https://forwarded.example.com';
