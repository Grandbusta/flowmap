export class Mailer {
  async sendVerification(email: string, token: string): Promise<void> {
    await this.send(email, 'Verify your email', `Your code: ${token}`);
  }

  async sendOrderConfirmation(email: string, orderId: string): Promise<void> {
    await this.send(email, 'Order confirmed', `Order ${orderId} is on its way`);
  }

  private async send(to: string, subject: string, body: string): Promise<void> {
    console.log('[mail]', to, subject, body);
  }
}
