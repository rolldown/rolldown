const { ...rest } = await import('./target.js');
rest.get = function () {
  return this.value;
};
console.log(rest.get());
