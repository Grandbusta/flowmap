import { createHash, randomBytes } from 'crypto';

export function hashPassword(password: string): string {
  return createHash('sha256').update(password).digest('hex');
}

export function randomToken(): string {
  return randomBytes(16).toString('hex');
}
