import type { Request, Response } from 'express';
import { UserService } from '../services/user.service';
import { UserRepository } from '../repositories/user.repository';
import { Mailer } from '../services/mailer';

export class UserController {
  constructor(private readonly users: UserService) {}

  create = async (req: Request, res: Response) => {
    const user = await this.users.register(req.body);
    res.status(201).json(user);
  };

  getById = async (req: Request, res: Response) => {
    res.json(await this.users.getById(req.params.id));
  };

  update = async (req: Request, res: Response) => {
    res.json(await this.users.updateProfile(req.params.id, req.body));
  };

  verifyEmail = async (req: Request, res: Response) => {
    await this.users.verifyEmail(req.params.id, req.body.token);
    res.status(204).end();
  };
}

export const userService = new UserService(new UserRepository(), new Mailer());
export const userController = new UserController(userService);
