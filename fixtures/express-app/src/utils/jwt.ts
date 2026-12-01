export interface TokenPayload { userId: string; role: 'user' | 'admin' }

export function verifyToken(token: string): TokenPayload | null {
  if (!token.startsWith('Bearer ')) return null;
  const [userId, role] = token.slice(7).split(':');
  return userId ? { userId, role: role === 'admin' ? 'admin' : 'user' } : null;
}
