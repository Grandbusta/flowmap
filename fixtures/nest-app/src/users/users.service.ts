import { ConflictException, Injectable, NotFoundException } from '@nestjs/common';
import * as bcrypt from 'bcrypt';
import { MailService } from '../common/mail.service';
import { CreateUserDto } from './dto/create-user.dto';
import { UpdateUserDto } from './dto/update-user.dto';
import { UsersRepository } from './users.repository';

@Injectable()
export class UsersService {
  constructor(
    private readonly users: UsersRepository,
    private readonly mail: MailService,
  ) {}

  async register(dto: CreateUserDto) {
    if (await this.users.findByEmail(dto.email)) {
      throw new ConflictException('email already registered');
    }
    const hash = await bcrypt.hash(dto.password, 10);
    const user = await this.users.insert(dto.email, hash);
    await this.mail.sendWelcomeEmail(user.email);
    return user;
  }

  async getProfile(id: string) {
    const user = await this.users.findById(id);
    if (!user) throw new NotFoundException();
    return user;
  }

  async updateProfile(id: string, dto: UpdateUserDto) {
    await this.getProfile(id);
    return this.users.update(id, dto);
  }
}
