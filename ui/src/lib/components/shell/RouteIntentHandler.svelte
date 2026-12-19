<script lang="ts">
	import { goto } from '$app/navigation';
	import { page as appPage } from '$app/state';
	import {
		ROUTE_INTENTS,
		hasRouteIntent,
		pathWithoutRouteIntent,
		type RouteIntentName
	} from '#lib/shell/route-intent.ts';

	interface Props {
		intent: RouteIntentName;
		onOpen: () => void;
	}

	let { intent, onOpen }: Props = $props();
	let consumed = false;

	$effect(() => {
		const definition = ROUTE_INTENTS[intent];
		const url = appPage.url;
		if (!hasRouteIntent(url, definition)) {
			consumed = false;
			return;
		}
		if (consumed) return;
		consumed = true;
		onOpen();
		void goto(pathWithoutRouteIntent(url, definition), {
			replace: true,
			shallow: true,
			state: appPage.state,
			reset: false
		});
	});
</script>
