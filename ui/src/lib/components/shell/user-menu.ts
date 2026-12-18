/**
 * Returns the class list for a UserMenu item.
 *
 * Selected states deliberately emit only their selected/danger text utility so
 * the base sidebar text color can never win by stylesheet order.
 */
export function menuItemClasses(selected: boolean, danger = false): string {
	const base =
		'w-full min-h-11 flex items-center gap-3 px-4 py-2.5 text-sm transition-colors duration-150 focus-visible:outline-hidden';
	if (danger) {
		return selected
			? `${base} bg-(--sidebar-hover) text-(--sidebar-danger-text)`
			: `${base} text-(--sidebar-text) hover:bg-(--sidebar-hover) hover:text-(--sidebar-danger-text) focus-visible:bg-(--sidebar-hover) focus-visible:text-(--sidebar-danger-text)`;
	}
	return selected
		? `${base} bg-(--sidebar-selected-bg) text-(--sidebar-selected-text)`
		: `${base} text-(--sidebar-text) hover:bg-(--sidebar-hover) hover:text-(--sidebar-text-strong) focus-visible:bg-(--sidebar-hover) focus-visible:text-(--sidebar-text-strong)`;
}
