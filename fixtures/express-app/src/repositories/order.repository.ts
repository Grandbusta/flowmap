import { db } from '../db/client';
import type { OrderItem } from '../dto/order.dto';

export interface OrderRow { id: string; userId: string; items: OrderItem[]; status: 'placed' | 'cancelled' }

export class OrderRepository {
  async insert(userId: string, items: OrderItem[]): Promise<OrderRow> {
    const rows = await db.query<OrderRow>('INSERT INTO orders (user_id, items) VALUES ($1, $2) RETURNING *', [userId, items]);
    return rows[0];
  }

  async listByUser(userId: string): Promise<OrderRow[]> {
    return db.query<OrderRow>('SELECT * FROM orders WHERE user_id = $1', [userId]);
  }

  async setStatus(id: string, status: OrderRow['status']): Promise<void> {
    await db.query('UPDATE orders SET status = $2 WHERE id = $1', [id, status]);
  }
}
