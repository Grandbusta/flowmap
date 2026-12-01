import { Router } from 'express';
import { placeOrder, listMyOrders, cancelOrder } from '../controllers/order.controller';
import { validateBody } from '../middleware/validate';
import { requireAuth } from '../middleware/auth';
import { CreateOrderSchema } from '../dto/order.dto';

export const orderRouter = Router();

orderRouter.use(requireAuth);
orderRouter.post('/', validateBody(CreateOrderSchema), placeOrder);
orderRouter.get('/', listMyOrders);
orderRouter.delete('/:id', cancelOrder);
