import type { Request, Response } from 'express';
import { OrderService } from '../services/order.service';
import { OrderRepository } from '../repositories/order.repository';
import { Mailer } from '../services/mailer';
import { userService } from './user.controller';

const orderService = new OrderService(new OrderRepository(), userService, new Mailer());

export async function placeOrder(req: Request, res: Response) {
  const order = await orderService.place((req as any).user.userId, req.body);
  res.status(201).json(order);
}

export async function listMyOrders(req: Request, res: Response) {
  res.json(await orderService.listForUser((req as any).user.userId));
}

export async function cancelOrder(req: Request, res: Response) {
  await orderService.cancel((req as any).user.userId, req.params.id);
  res.status(204).end();
}
