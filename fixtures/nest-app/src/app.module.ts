import { Module } from '@nestjs/common';
import { UsersController } from './users/users.controller';
import { UsersService } from './users/users.service';
import { UsersRepository } from './users/users.repository';
import { MailService } from './common/mail.service';

@Module({ controllers: [UsersController], providers: [UsersService, UsersRepository, MailService] })
export class AppModule {}
