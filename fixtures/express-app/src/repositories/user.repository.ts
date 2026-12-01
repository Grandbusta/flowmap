import { db } from '../db/client';

export interface UserRow { id: string; email: string; name: string; passwordHash: string; emailVerified: boolean; verifyToken?: string }

export class UserRepository {
  async findById(id: string): Promise<UserRow | undefined> {
    const rows = await db.query<UserRow>('SELECT * FROM users WHERE id = $1', [id]);
    return rows[0];
  }

  async findByEmail(email: string): Promise<UserRow | undefined> {
    const rows = await db.query<UserRow>('SELECT * FROM users WHERE email = $1', [email]);
    return rows[0];
  }

  async insert(user: Omit<UserRow, 'id'>): Promise<UserRow> {
    const rows = await db.query<UserRow>('INSERT INTO users (email, name, password_hash) VALUES ($1, $2, $3) RETURNING *', [user.email, user.name, user.passwordHash]);
    return rows[0];
  }

  async update(id: string, patch: Partial<UserRow>): Promise<UserRow> {
    const rows = await db.query<UserRow>('UPDATE users SET data = $2 WHERE id = $1 RETURNING *', [id, patch]);
    return rows[0];
  }
}
