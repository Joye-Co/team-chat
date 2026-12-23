import { bindings, defineConfig, exports, triggers } from "cf/config";

// D1 migrations live in ./migrations and are applied via `cf d1 migrations apply <id> --dir ./migrations`
// (see package.json `db:migrate:local`).
export default defineConfig({
	worker: {
		name: "chat-api",
		compatibilityDate: "2026-10-15",
		compatibilityFlags: [
			"nodejs_compat",
		],
		entrypoint: "src/index.ts",
		observability: {
			enabled: true,
			logs: {
				enabled: true,
				invocationLogs: false,
			},
		},
		triggers: [
			triggers.scheduled({
				schedule: "0 3 * * *",
			}),
			triggers.scheduled({
				schedule: "0 * * * *",
			}),
		],
		env: {
			ENVIRONMENT: bindings.text("local"),
			VERSION: bindings.text("0.0.0-dev"),
			DB: bindings.d1({
				name: "chat-local",
				id: "00000000-0000-4000-8000-000000000000",
			}),
			FILES: bindings.r2({
				name: "chat-files-local",
			}),
			MEMBER_GATEWAY: bindings.durableObject({
				/**
				 * cf migrate: `MEMBER_GATEWAY` binds to `MemberGateway`, which this Worker exports. Use `exports.MemberGateway` from `cloudflare:workers` (or `ctx.exports.MemberGateway`) instead: it's typed, and in a Preview it stays inside the Preview. Then remove `MEMBER_GATEWAY` from `worker.env`.
				 * @see https://developers.cloudflare.com/workers/runtime-apis/context/#exports
				 */
				worker: "chat-api",
				exportName: "MemberGateway",
			}),
			GROUP_ROOM: bindings.durableObject({
				/**
				 * cf migrate: `GROUP_ROOM` binds to `GroupRoom`, which this Worker exports. Use `exports.GroupRoom` from `cloudflare:workers` (or `ctx.exports.GroupRoom`) instead: it's typed, and in a Preview it stays inside the Preview. Then remove `GROUP_ROOM` from `worker.env`.
				 * @see https://developers.cloudflare.com/workers/runtime-apis/context/#exports
				 */
				worker: "chat-api",
				exportName: "GroupRoom",
			}),
			BOT_DESK: bindings.durableObject({
				/**
				 * cf migrate: `BOT_DESK` binds to `BotDesk`, which this Worker exports. Use `exports.BotDesk` from `cloudflare:workers` (or `ctx.exports.BotDesk`) instead: it's typed, and in a Preview it stays inside the Preview. Then remove `BOT_DESK` from `worker.env`.
				 * @see https://developers.cloudflare.com/workers/runtime-apis/context/#exports
				 */
				worker: "chat-api",
				exportName: "BotDesk",
			}),
			MACHINE_LINK: bindings.durableObject({
				/**
				 * cf migrate: `MACHINE_LINK` binds to `MachineLink`, which this Worker exports. Use `exports.MachineLink` from `cloudflare:workers` (or `ctx.exports.MachineLink`) instead: it's typed, and in a Preview it stays inside the Preview. Then remove `MACHINE_LINK` from `worker.env`.
				 * @see https://developers.cloudflare.com/workers/runtime-apis/context/#exports
				 */
				worker: "chat-api",
				exportName: "MachineLink",
			}),
		},
		exports: {
			MemberGateway: exports.durableObject({
				storage: "sqlite",
			}),
			GroupRoom: exports.durableObject({
				storage: "sqlite",
			}),
			BotDesk: exports.durableObject({
				storage: "sqlite",
			}),
			MachineLink: exports.durableObject({
				storage: "sqlite",
			}),
		},
	},
});
