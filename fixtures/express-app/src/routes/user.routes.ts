import { Router } from 'express';
import { userController } from '../controllers/user.controller';
import { validateBody } from '../middleware/validate';
import { requireAuth } from '../middleware/auth';
import { CreateUserSchema, UpdateUserSchema } from '../dto/user.dto';

export const userRouter = Router();

userRouter.post('/', validateBody(CreateUserSchema), userController.create);
userRouter.get('/:id', requireAuth, userController.getById);
userRouter.patch('/:id', requireAuth, validateBody(UpdateUserSchema), userController.update);
userRouter.post('/:id/verify-email', userController.verifyEmail);
