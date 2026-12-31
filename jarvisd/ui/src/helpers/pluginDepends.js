// Подсказки по depends: чего не хватает плагину из уже установленного списка.
// Ничего не блокирует — только текст и ссылка, куда сходить.
export function pluginDepends(depends, installed) {
  const byId = new Map((installed || []).map((p) => [p.id, p]));
  return (depends || []).flatMap((id) => {
    const dep = byId.get(id);
    if (!dep) return [{ id, text: `Установите плагин ${id}`, href: "/plugins" }];
    if (dep.enabled === false) {
      const name = dep.name || id;
      return [{ id, text: `Включите плагин ${name}`, href: "/plugins/" + encodeURIComponent(id) }];
    }
    return [];
  });
}
