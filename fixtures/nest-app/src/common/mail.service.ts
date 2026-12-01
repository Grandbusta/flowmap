import { Injectable } from '@nestjs/common';

@Injectable()
export class MailService {
  async sendWelcomeEmail(to: string) {
    console.log(`welcome mail to ${to}`);
  }
}
