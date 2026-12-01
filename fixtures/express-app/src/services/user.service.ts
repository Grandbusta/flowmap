import { UserRepository, UserRow } from '../repositories/user.repository';
import { Mailer } from './mailer';
import { normalizeEmail } from '../utils/validators';
import { hashPassword, randomToken } from '../utils/crypto';
import { ConflictError, NotFoundError, ValidationError } from '../errors';
import type { CreateUserInput, UpdateUserInput } from '../dto/user.dto';

export class UserService {
  constructor(private readonly repo: UserRepository, private readonly mailer: Mailer) {}

  async register(input: CreateUserInput): Promise<UserRow> {
    const email = normalizeEmail(input.email);
    if (await this.repo.findByEmail(email)) throw new ConflictError('Email already registered');
    const token = randomToken();
    const user = await this.repo.insert({ email, name: input.name, passwordHash: hashPassword(input.password), emailVerified: false, verifyToken: token });
    await this.mailer.sendVerification(email, token);
    return user;
  }

  async getById(id: string): Promise<UserRow> {
    const user = await this.repo.findById(id);
    if (!user) throw new NotFoundError(`User ${id} not found`);
    return user;
  }

  async updateProfile(id: string, input: UpdateUserInput): Promise<UserRow> {
    const current = await this.getById(id);
    const patch: Partial<UserRow> = { name: input.name ?? current.name };
    if (input.email && normalizeEmail(input.email) !== current.email) {
      const email = normalizeEmail(input.email);
      if (await this.repo.findByEmail(email)) throw new ConflictError('Email already in use');
      patch.email = email;
      patch.emailVerified = false;
      patch.verifyToken = randomToken();
      await this.mailer.sendVerification(email, patch.verifyToken);
    }
    return this.repo.update(id, patch);
  }

  async verifyEmail(id: string, token: string): Promise<void> {
    const user = await this.getById(id);
    if (user.verifyToken !== token) throw new ValidationError('token', 'Invalid verification token');
    await this.repo.update(id, { emailVerified: true, verifyToken: undefined });
  }
}
