import { z } from "@oh-my-pi/omptype/zod";
import type { Reply } from "../engine/protocol.ts";

const rowsDetails = z.object({
	kind: z.literal("rows"),
	columns: z.array(z.string()),
	rows: z.array(z.record(z.unknown())),
	truncated: z.boolean(),
});

const changesDetails = z.object({
	kind: z.literal("changes"),
	changes: z.number(),
});

const exportedDetails = z.object({
	path: z.string(),
	format: z.enum(["parquet", "csv", "json"]),
	rows: z.number(),
	columns: z.array(z.string()),
});

export type RowsDetails = z.infer<typeof rowsDetails>;
export type ChangesDetails = z.infer<typeof changesDetails>;
export type ExportedDetails = z.infer<typeof exportedDetails>;

export type Details = RowsDetails | ChangesDetails | ExportedDetails;

export type QueryDetails = RowsDetails | ChangesDetails | ({ readonly kind: "exported" } & ExportedDetails);

export function rowKeys(columns: readonly string[]): string[] {
	const seen = new Map<string, number>();
	return columns.map((column) => {
		const count = seen.get(column) ?? 0;
		seen.set(column, count + 1);
		return count === 0 ? column : `${column}:${count}`;
	});
}

export function parseDetails(raw: unknown): QueryDetails | undefined {
	const rows = rowsDetails.safeParse(raw);
	if (rows.success) return rows.data;
	const changes = changesDetails.safeParse(raw);
	if (changes.success) return changes.data;
	const exported = exportedDetails.safeParse(raw);
	if (exported.success) return { kind: "exported", ...exported.data };
	return undefined;
}

export function queryDetails(opName: string, reply: Reply): Details {
	switch (reply.kind) {
		case "sqlRows":
			return { kind: "rows", columns: reply.columns, rows: reply.rows, truncated: reply.truncated };
		case "changes":
			return { kind: "changes", changes: reply.changes };
		case "exported":
			return { path: reply.path, format: reply.format, rows: reply.rows, columns: reply.columns };
		case "rows":
		case "page":
		case "resource":
		case "directory":
		case "entries":
		case "located":
			throw new Error(`the engine answered ${opName} with a ${reply.kind} reply`);
		default: {
			const unreachable: never = reply;
			throw new Error(`Unhandled reply ${String(unreachable)}`);
		}
	}
}
