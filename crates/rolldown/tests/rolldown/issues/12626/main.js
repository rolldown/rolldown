import "./setup.cjs";
const { Icon } = await import("./index.js");
if (Icon !== "icon") {
  throw new Error(`expected icon, got ${Icon}`);
}
console.log(Icon);
