export const SvgIcon = { muiName: 'SvgIcon' };

export function createIcon(name) {
  return SvgIcon.muiName + '-' + name;
}
console.log('createIcon');
