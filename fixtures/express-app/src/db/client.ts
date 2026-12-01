type Row = Record<string, unknown>;
const tables: Record<string, Row[]> = { users: [], orders: [] };

export const db = {
  async query<T = Row>(sql: string, params: unknown[] = []): Promise<T[]> {
    const table = sql.match(/(?:FROM|INTO|UPDATE)\s+(\w+)/i)?.[1] ?? '';
    void params;
    return (tables[table] ?? []) as T[];
  },
};
