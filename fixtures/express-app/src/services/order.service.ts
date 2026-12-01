import { OrderRepository, OrderRow } from '../repositories/order.repository';
import { UserService } from './user.service';
import { Mailer } from './mailer';
import type { CreateOrderInput } from '../dto/order.dto';
import { NotFoundError } from '../errors';

export class OrderService {
  constructor(private readonly orders: OrderRepository, private readonly users: UserService, private readonly mailer: Mailer) {}

  async place(userId: string, input: CreateOrderInput): Promise<OrderRow> {
    const user = await this.users.getById(userId);
    const order = await this.orders.insert(userId, input.items);
    await this.mailer.sendOrderConfirmation(user.email, order.id);
    return order;
  }

  async listForUser(userId: string): Promise<OrderRow[]> {
    return this.orders.listByUser(userId);
  }

  async cancel(userId: string, orderId: string): Promise<void> {
    const mine = await this.orders.listByUser(userId);
    if (!mine.some((o) => o.id === orderId)) throw new NotFoundError('Order not found');
    await this.orders.setStatus(orderId, 'cancelled');
  }
}
