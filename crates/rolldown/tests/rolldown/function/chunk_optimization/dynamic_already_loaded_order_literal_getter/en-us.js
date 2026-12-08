var data = {
  get about() {
    (globalThis.__order ??= []).push('read');
    return 'About';
  },
};
export default data;
export var about = data.about;
