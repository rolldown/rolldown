const aliased = /* #__NO_SIDE_EFFECTS__ */ () => {
  globalThis.log.push('DEAD_aliased');
  return [1, 2];
};

export { aliased as t };
