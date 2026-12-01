import { Injectable } from '@nestjs/common';
import { InjectRepository } from '@nestjs/typeorm';
import { Repository } from 'typeorm';
import { UserEntity } from './user.entity';

@Injectable()
export class UsersRepository {
  constructor(@InjectRepository(UserEntity) private readonly repo: Repository<UserEntity>) {}

  findByEmail(email: string) {
    return this.repo.findOne({ where: { email } });
  }

  findById(id: string) {
    return this.repo.findOne({ where: { id } });
  }

  insert(email: string, passwordHash: string) {
    return this.repo.save(this.repo.create({ email, passwordHash }));
  }

  update(id: string, changes: Partial<UserEntity>) {
    return this.repo.update(id, changes);
  }
}
