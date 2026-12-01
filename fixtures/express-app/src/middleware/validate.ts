import type { Request, Response, NextFunction } from 'express';
import type { Schema } from '../dto/user.dto';
import { ValidationError } from '../errors';

export const validateBody = <T>(schema: Schema<T>) => (req: Request, res: Response, next: NextFunction) => {
  try {
    req.body = schema.parse(req.body);
    next();
  } catch (err) {
    if (err instanceof ValidationError) {
      res.status(400).json({ field: err.field, error: err.message });
      return;
    }
    next(err);
  }
};
