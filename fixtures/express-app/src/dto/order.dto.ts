import { ValidationError } from '../errors';
import type { Schema } from './user.dto';

export interface OrderItem { sku: string; qty: number }
export interface CreateOrderInput { items: OrderItem[] }

export const CreateOrderSchema: Schema<CreateOrderInput> = {
  parse(input) {
    const body = input as { items?: OrderItem[] };
    if (!Array.isArray(body.items) || body.items.length === 0) throw new ValidationError('items', 'No items');
    for (const item of body.items) {
      if (item.qty <= 0) throw new ValidationError('qty', 'Quantity must be positive');
    }
    return { items: body.items };
  },
};
