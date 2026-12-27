/**
 * Umbral de miembros por encima del cual se activa el windowing (virtual
 * scroll manual). Por debajo, el roster se renderiza completo sin overhead.
 */
export const WINDOW_THRESHOLD = 100;

/**
 * Agrupa miembros por rol destacado (hoisted), luego el bucket "Sin Rol",
 * y separa online/offline dentro de cada grupo.
 * @param {Array<{id:string,name:string,roleId:string|null,status:'online'|'offline'}>} members
 * @param {Array<{id:string,label:string,hoist:boolean,position:number}>} roles
 * @returns {Array<{id:string,label:string,online:Array,offline:Array}>}
 */
export function groupMembers(members, roles) {
  const hoistedRoles = [...roles].filter((r) => r.hoist).sort((a, b) => a.position - b.position);

  const groups = hoistedRoles.map((role) => ({
    id: role.id,
    label: role.label,
    online: [],
    offline: [],
  }));

  const defaultGroup = { id: "__default__", label: "Sin Rol", online: [], offline: [] };

  const roleToGroup = new Map(groups.map((g) => [g.id, g]));

  for (const member of members) {
    const targetGroup = (member.roleId && roleToGroup.get(member.roleId)) || defaultGroup;
    const bucket = member.status === "online" ? targetGroup.online : targetGroup.offline;
    bucket.push(member);
  }

  const sortByName = (a, b) => a.name.localeCompare(b.name);
  for (const g of groups) {
    g.online.sort(sortByName);
    g.offline.sort(sortByName);
  }
  defaultGroup.online.sort(sortByName);
  defaultGroup.offline.sort(sortByName);

  const nonEmptyHoisted = groups.filter((g) => g.online.length > 0 || g.offline.length > 0);

  return [...nonEmptyHoisted, defaultGroup];
}

/**
 * Calcula la ventana visible de una lista larga (virtual scroll manual con
 * altura de fila fija). Por debajo de `threshold` retorna la lista completa
 * sin activar windowing.
 * @param {Array} items
 * @param {number} scrollTop
 * @param {number} containerHeight
 * @param {number} rowHeight
 * @param {number} [threshold]
 * @returns {{items: Array, offsetTop: number, totalHeight: number, windowed: boolean}}
 */
export function windowSlice(
  items,
  scrollTop,
  containerHeight,
  rowHeight,
  threshold = WINDOW_THRESHOLD,
) {
  const totalHeight = items.length * rowHeight;

  if (items.length <= threshold) {
    return { items, offsetTop: 0, totalHeight, windowed: false };
  }

  const overscan = 4;
  const startIndex = Math.max(0, Math.floor(scrollTop / rowHeight) - overscan);
  const visibleCount = Math.ceil(containerHeight / rowHeight) + overscan * 2;
  const endIndex = Math.min(items.length, startIndex + visibleCount);

  return {
    items: items.slice(startIndex, endIndex),
    offsetTop: startIndex * rowHeight,
    totalHeight,
    windowed: true,
  };
}
