import { ValidationError } from '../errors';
import { isValidEmail, isStrongPassword } from '../utils/validators';

export interface Schema<T> { parse(input: unknown): T }

export interface CreateUserInput { email: string; password: string; name: string }
export interface UpdateUserInput { email?: string; name?: string }

export const CreateUserSchema: Schema<CreateUserInput> = {
  parse(input) {
    const body = input as Record<string, unknown>;
    if (!isValidEmail(body.email as string)) throw new ValidationError('email', 'Invalid email');
    if (!isStrongPassword(body.password as string)) throw new ValidationError('password', 'Weak password');
    if (!body.name) throw new ValidationError('name', 'Name is required');
    return { email: body.email as string, password: body.password as string, name: body.name as string };
  },
};

export const UpdateUserSchema: Schema<UpdateUserInput> = {
  parse(input) {
    const body = input as Record<string, unknown>;
    if (body.email !== undefined && !isValidEmail(body.email as string)) {
      throw new ValidationError('email', 'Invalid email');
    }
    return { email: body.email as string | undefined, name: body.name as string | undefined };
  },
};
