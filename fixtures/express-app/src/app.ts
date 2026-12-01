import express from 'express';
import { userRouter } from './routes/user.routes';
import { orderRouter } from './routes/order.routes';

const app = express();
app.use(express.json());
app.use('/api/users', userRouter);
app.use('/api/orders', orderRouter);

app.get('/health', (_req, res) => {
  res.json({ ok: true });
});

export default app;
