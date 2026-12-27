/* @__NO_SIDE_EFFECTS__ */
function local() {
  return 1;
}
eval("local = () => globalThis.calls.push('eval')");
local();
