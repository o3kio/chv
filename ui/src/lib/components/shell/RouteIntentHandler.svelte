<script lang="ts">
	import { afterNavigate } from '$app/navigation';
	import { page as appPage } from '$app/state';
	import {
		ROUTE_INTENTS,
		hasRouteIntent,
		pathWithoutRouteIntent,
		type RouteIntentName
	} from '#lib/shell/route-intent.ts';
	import { replaceCurrentUrl } from '#lib/webui/url-navigation.ts';

	interface Props {
		intent: RouteIntentName;
		onOpen: () => void;
	}

	let { intent, onOpen }: Props = $props();
	let consumed = false;

	afterNavigate(() => {
		const definition = ROUTE_INTENTS[intent];
		const url = appPage.url;
		if (!hasRouteIntent(url, definition)) {
			consumed = false;
			return;
		}
		if (consumed) return;
		consumed = true;
		onOpen();
		void replaceCurrentUrl((current) => pathWithoutRouteIntent(current, definition)).catch(() => {});
	});
</script>
