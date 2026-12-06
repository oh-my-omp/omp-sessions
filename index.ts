import type { ExtensionAPI } from "@oh-my-pi/pi-coding-agent";
import { applyActiveTools } from "./omomp-shared/active-tools.ts";
import { registerToolTopics } from "./omomp-shared/internal-url.ts";
import { omompTool } from "./omomp-shared/tool-entry.ts";
import { archiveBridgeResult } from "./src/archive-bridge.ts";
import { QueryProcesses } from "./src/engine/query.ts";
import { errorText } from "./src/errors.ts";
import { sessionQuerySqlTopic, sessionQueryTool, TOOL } from "./src/query/tool.ts";

export default function ompSessions(pi: ExtensionAPI): void {
	try {
		registerToolTopics("omp-sessions", [sessionQuerySqlTopic()]);
	} catch (error) {
		pi.logger.warn("omp-sessions: help:// topic registration failed", { error: errorText(error) });
	}
	const processes = new QueryProcesses(pi.logger);
	pi.registerTool(omompTool({ ...sessionQueryTool(processes), defaultInactive: true }));
	pi.on("tool_result", (event) => archiveBridgeResult(event));
	pi.on("session_start", async () => {
		try {
			const active = new Set(pi.getActiveTools());
			const names = pi
				.getAllTools()
				.map((tool) => tool.name)
				.filter((name) => active.has(name) || name === TOOL);
			await applyActiveTools(pi, names);
		} catch (error) {
			pi.logger.warn("omp-sessions: session_query activation failed", { error: errorText(error) });
		}
	});
	pi.on("session_switch", () => processes.close());
	pi.on("session_shutdown", () => processes.close());
}
