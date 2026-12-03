const modules1 = import.meta.glob(`./dir/*.js`, { eager: true, import: `default` });

const modules2 = import.meta.glob('./dir/*.js', {
  eager: true,
  query: `?raw`,
  import: 'default',
});

export { modules1, modules2 };
