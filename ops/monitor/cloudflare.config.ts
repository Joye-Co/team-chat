import { bindings, defineConfig, exports, triggers } from "cf/config";

/**
 * Wrangler environments are selected through ctx.mode and the cf --mode flag.
 * @see https://developers.cloudflare.com/workers/wrangler/environments/
 */

export default defineConfig((ctx) => {
	switch (ctx.mode) {
		case "development":
		case "dev": {
			return {
				worker: {
					name: "chat-monitor-local",
					compatibilityDate: "2026-10-15",
					compatibilityFlags: [
						"nodejs_compat",
					],
					entrypoint: "src/index.ts",
					observability: {
						enabled: true,
						logs: {
							enabled: true,
							invocationLogs: true,
						},
					},
					triggers: [
						triggers.scheduled({
							schedule: "*/5 * * * *",
						}),
					],
					env: {
						TARGETS: bindings.text("[{\"name\":\"local\",\"baseUrl\":\"http://127.0.0.1:8798\",\"opsGroup\":\"ops\",\"tokenSecret\":\"MONITOR_TOKEN_LOCAL\"}]"),
						FAIL_THRESHOLD: bindings.text("2"),
						SUMMARY_HOUR_UTC: bindings.text("1"),
						MONITOR_STATE: bindings.durableObject({
							/**
							 * cf migrate: `MONITOR_STATE` binds to `MonitorState`, which this Worker exports. Use `exports.MonitorState` from `cloudflare:workers` (or `ctx.exports.MonitorState`) instead: it's typed, and in a Preview it stays inside the Preview. Then remove `MONITOR_STATE` from `worker.env`.
							 * @see https://developers.cloudflare.com/workers/runtime-apis/context/#exports
							 */
							worker: "chat-monitor-local",
							exportName: "MonitorState",
						}),
					},
					exports: {
						MonitorState: exports.durableObject({
							storage: "sqlite",
						}),
					},
				},
			};
		}
		default: {
			return {
				worker: {
					name: "chat-monitor",
					compatibilityDate: "2026-10-15",
					compatibilityFlags: [
						"nodejs_compat",
					],
					entrypoint: "src/index.ts",
					observability: {
						enabled: true,
						logs: {
							enabled: true,
							invocationLogs: true,
						},
					},
					triggers: [
						triggers.scheduled({
							schedule: "*/5 * * * *",
						}),
					],
					env: {
						TARGETS: bindings.text("[{\"name\":\"production\",\"baseUrl\":\"https://chat-api-prod.example.workers.dev\",\"service\":\"API_PRODUCTION\",\"opsGroup\":\"运维\",\"probeGroup\":\"监测\",\"tokenSecret\":\"MONITOR_TOKEN_PRODUCTION\"},{\"name\":\"staging\",\"baseUrl\":\"https://chat-api-staging.example.workers.dev\",\"service\":\"API_STAGING\",\"opsGroup\":\"运维\",\"probeGroup\":\"监测\",\"tokenSecret\":\"MONITOR_TOKEN_STAGING\"}]"),
						FAIL_THRESHOLD: bindings.text("2"),
						SUMMARY_HOUR_UTC: bindings.text("1"),
						API_PRODUCTION: bindings.worker({
							worker: "chat-api-prod",
						}),
						API_STAGING: bindings.worker({
							worker: "chat-api-staging",
						}),
						MONITOR_STATE: bindings.durableObject({
							/**
							 * cf migrate: `MONITOR_STATE` binds to `MonitorState`, which this Worker exports. Use `exports.MonitorState` from `cloudflare:workers` (or `ctx.exports.MonitorState`) instead: it's typed, and in a Preview it stays inside the Preview. Then remove `MONITOR_STATE` from `worker.env`.
							 * @see https://developers.cloudflare.com/workers/runtime-apis/context/#exports
							 */
							worker: "chat-monitor",
							exportName: "MonitorState",
						}),
					},
					exports: {
						MonitorState: exports.durableObject({
							storage: "sqlite",
						}),
					},
				},
			};
		}
	}
});
