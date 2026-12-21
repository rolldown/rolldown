export const app = import('./target.mjs').then(({ done, ...rest }) => {
  console.log(rest.get());
  return done;
});
