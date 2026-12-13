// SPDX-License-Identifier: GPL-2.0-only
/*
 * DSP Group DVF99 UART, with console and earlycon support.
 */

#include <linux/clk.h>
#include <linux/console.h>
#include <linux/delay.h>
#include <linux/init.h>
#include <linux/io.h>
#include <linux/iopoll.h>
#include <linux/module.h>
#include <linux/of.h>
#include <linux/platform_device.h>
#include <linux/reset.h>
#include <linux/serial.h>
#include <linux/serial_core.h>
#include <linux/tty.h>
#include <linux/tty_flip.h>

#define DSPG_UART_CTL		0x00
#define  CTL_ENABLE		BIT(0)
#define DSPG_UART_CFG		0x04
#define  CFG_CS7		BIT(2)
#define  CFG_CSTOPB		BIT(4)
#define  CFG_PARODD		BIT(5)
#define  CFG_PARENB		BIT(6)
#define  CFG_CRTSCTS		(BIT(9) | BIT(10))
#define  CFG_BREAK_DET		BIT(11)
#define DSPG_UART_INT_DIV	0x08
#define DSPG_UART_FRAC_DIV	0x0c
#define DSPG_UART_TX_WM		0x10
#define DSPG_UART_RX_WM		0x14
#define DSPG_UART_ISR		0x18
#define DSPG_UART_IER		0x1c
#define DSPG_UART_ICR		0x20
#define  INT_TX_OVER		BIT(0)
#define  INT_TX_WM		BIT(1)
#define  INT_RX_UNDER		BIT(8)
#define  INT_RX_OVER		BIT(9)
#define  INT_RX_WM		BIT(10)
#define  INT_RX_TIMEOUT		BIT(11)
#define  INT_BREAK		BIT(12)
#define  INT_RX_ALL		(INT_RX_OVER | INT_RX_WM | INT_RX_TIMEOUT | \
				 INT_BREAK)
#define  INT_ALL		(INT_TX_OVER | INT_TX_WM | INT_RX_UNDER | \
				 INT_RX_ALL)
#define DSPG_UART_TX_DATA	0x2c
#define DSPG_UART_RX_DATA	0x30
#define  RX_PARITY_ERR		BIT(9)
#define  RX_FRAME_ERR		BIT(10)
#define DSPG_UART_STAT		0x34
#define  STAT_TX_EMPTY		BIT(0)
#define  STAT_TX_FULL		BIT(1)
#define  STAT_CTS		BIT(3)
#define  STAT_RX_EMPTY		BIT(8)

#define DSPG_UART_FIFO		128
#define DSPG_UART_NR		2

/*
 * The serial core needs a type other than PORT_UNKNOWN for a present port.
 * New drivers no longer get a PORT_* number, so this one uses 1, as other
 * drivers without one do.
 */
#define DSPG_UART_TYPE		1

struct dspg_uart {
	struct uart_port port;
	struct clk *clk;
	u16 ier;
};

static struct dspg_uart *dspg_uart_ports[DSPG_UART_NR];

static inline struct dspg_uart *to_dspg_uart(struct uart_port *port)
{
	return container_of(port, struct dspg_uart, port);
}

static inline u16 dspg_uart_read(struct uart_port *port, unsigned int reg)
{
	return readw(port->membase + reg);
}

static inline void dspg_uart_write(struct uart_port *port, unsigned int reg,
				   u16 val)
{
	writew(val, port->membase + reg);
}

static void dspg_uart_update_ier(struct uart_port *port, u16 set, u16 clear)
{
	struct dspg_uart *up = to_dspg_uart(port);

	up->ier = (up->ier & ~clear) | set;
	dspg_uart_write(port, DSPG_UART_IER, up->ier);
}

static unsigned int dspg_uart_tx_empty(struct uart_port *port)
{
	return dspg_uart_read(port, DSPG_UART_STAT) & STAT_TX_EMPTY ?
		TIOCSER_TEMT : 0;
}

static void dspg_uart_set_mctrl(struct uart_port *port, unsigned int mctrl)
{
}

static unsigned int dspg_uart_get_mctrl(struct uart_port *port)
{
	return TIOCM_CAR | TIOCM_DSR | TIOCM_CTS;
}

static void dspg_uart_stop_tx(struct uart_port *port)
{
	dspg_uart_update_ier(port, 0, INT_TX_WM);
}

/* TX_WM stays asserted while the TX FIFO is below the watermark. */
static void dspg_uart_start_tx(struct uart_port *port)
{
	dspg_uart_update_ier(port, INT_TX_WM, 0);
}

static void dspg_uart_stop_rx(struct uart_port *port)
{
	dspg_uart_update_ier(port, 0, INT_RX_ALL);
}

static void dspg_uart_break_ctl(struct uart_port *port, int ctl)
{
}

static void dspg_uart_rx_chars(struct uart_port *port, u16 isr)
{
	struct tty_port *tport = &port->state->port;
	unsigned int max = DSPG_UART_FIFO;

	if (isr & INT_BREAK) {
		port->icount.brk++;
		if (uart_handle_break(port))
			isr &= ~INT_BREAK;
	}
	if (isr & INT_RX_OVER) {
		port->icount.overrun++;
		tty_insert_flip_char(tport, 0, TTY_OVERRUN);
	}

	while (max-- &&
	       !(dspg_uart_read(port, DSPG_UART_STAT) & STAT_RX_EMPTY)) {
		u16 data = dspg_uart_read(port, DSPG_UART_RX_DATA);
		u8 ch = data & 0xff;
		u8 flag = TTY_NORMAL;

		port->icount.rx++;
		if (data & RX_FRAME_ERR) {
			port->icount.frame++;
			flag = TTY_FRAME;
		} else if (data & RX_PARITY_ERR) {
			port->icount.parity++;
			flag = TTY_PARITY;
		}

		if (uart_prepare_sysrq_char(port, ch))
			continue;
		uart_insert_char(port, 0, 0, ch, flag);
	}

	tty_flip_buffer_push(tport);
}

static void dspg_uart_tx_chars(struct uart_port *port)
{
	u8 ch;

	uart_port_tx_limited(port, ch, DSPG_UART_FIFO,
		!(dspg_uart_read(port, DSPG_UART_STAT) & STAT_TX_FULL),
		dspg_uart_write(port, DSPG_UART_TX_DATA, ch),
		({}));
}

static irqreturn_t dspg_uart_irq(int irq, void *dev_id)
{
	struct uart_port *port = dev_id;
	u16 isr;

	uart_port_lock(port);
	isr = dspg_uart_read(port, DSPG_UART_ISR) & to_dspg_uart(port)->ier;
	if (isr)
		dspg_uart_write(port, DSPG_UART_ICR, isr);
	if (isr & INT_RX_ALL)
		dspg_uart_rx_chars(port, isr);
	if (isr & INT_TX_WM)
		dspg_uart_tx_chars(port);
	uart_unlock_and_check_sysrq(port);

	return isr ? IRQ_HANDLED : IRQ_NONE;
}

static int dspg_uart_startup(struct uart_port *port)
{
	unsigned long flags;
	int ret;

	uart_port_lock_irqsave(port, &flags);
	to_dspg_uart(port)->ier = 0;
	dspg_uart_write(port, DSPG_UART_IER, 0);
	dspg_uart_write(port, DSPG_UART_ICR, INT_ALL);
	dspg_uart_write(port, DSPG_UART_TX_WM, DSPG_UART_FIFO / 2);
	dspg_uart_write(port, DSPG_UART_RX_WM, DSPG_UART_FIFO / 2);
	dspg_uart_write(port, DSPG_UART_CTL, CTL_ENABLE);
	uart_port_unlock_irqrestore(port, flags);

	ret = request_irq(port->irq, dspg_uart_irq, 0, dev_name(port->dev),
			  port);
	if (ret)
		return ret;

	uart_port_lock_irqsave(port, &flags);
	dspg_uart_update_ier(port, INT_RX_ALL, 0);
	uart_port_unlock_irqrestore(port, flags);

	return 0;
}

static void dspg_uart_shutdown(struct uart_port *port)
{
	unsigned long flags;

	uart_port_lock_irqsave(port, &flags);
	dspg_uart_update_ier(port, 0, INT_ALL);
	uart_port_unlock_irqrestore(port, flags);

	free_irq(port->irq, port);
}

/*
 * Divisor in sixteenths: at least 0x31, never a zero fraction, otherwise the
 * closer of the two candidates.
 */
static unsigned int dspg_uart_divisor(unsigned int clk, unsigned int baud)
{
	unsigned int div = clk / baud;

	if (div < 0x30)
		return 0x31;
	if ((div & 0xf) == 0)
		return div + 1;
	if ((div & 0xf) == 0xf)
		return div;
	if (clk / div - baud <= baud - clk / (div + 1))
		return div;
	return div + 1;
}

static void dspg_uart_set_termios(struct uart_port *port,
				  struct ktermios *termios,
				  const struct ktermios *old)
{
	unsigned int baud, div16;
	unsigned long flags;
	u16 cfg = 0;
	u16 stat;

	termios->c_cflag &= ~CMSPAR;
	if ((termios->c_cflag & CSIZE) == CS7) {
		cfg |= CFG_CS7;
	} else {
		termios->c_cflag &= ~CSIZE;
		termios->c_cflag |= CS8;
	}
	if (termios->c_cflag & CSTOPB)
		cfg |= CFG_CSTOPB;
	if (termios->c_cflag & PARENB) {
		cfg |= CFG_PARENB;
		if (termios->c_cflag & PARODD)
			cfg |= CFG_PARODD;
	}
	if (termios->c_cflag & CRTSCTS)
		cfg |= CFG_CRTSCTS;
	if (!(termios->c_iflag & IGNBRK))
		cfg |= CFG_BREAK_DET;

	baud = uart_get_baud_rate(port, termios, old, 0, port->uartclk / 16);
	div16 = dspg_uart_divisor(port->uartclk, baud);

	/* Let the FIFO drain at the old rate. */
	readw_poll_timeout_atomic(port->membase + DSPG_UART_STAT, stat,
				  stat & STAT_TX_EMPTY, 10, 100000);

	uart_port_lock_irqsave(port, &flags);
	dspg_uart_write(port, DSPG_UART_CTL, 0);
	dspg_uart_write(port, DSPG_UART_CFG, cfg);
	dspg_uart_write(port, DSPG_UART_INT_DIV, div16 >> 4);
	dspg_uart_write(port, DSPG_UART_FRAC_DIV, div16 & 0xf);
	dspg_uart_write(port, DSPG_UART_CTL, CTL_ENABLE);

	port->read_status_mask = 0;
	port->ignore_status_mask = 0;
	uart_update_timeout(port, termios->c_cflag, baud);
	uart_port_unlock_irqrestore(port, flags);

	if (tty_termios_baud_rate(termios))
		tty_termios_encode_baud_rate(termios, baud, baud);
}

static const char *dspg_uart_type(struct uart_port *port)
{
	return port->type == DSPG_UART_TYPE ? "DSPG_UART" : NULL;
}

static void dspg_uart_release_port(struct uart_port *port)
{
}

static int dspg_uart_request_port(struct uart_port *port)
{
	return 0;
}

static void dspg_uart_config_port(struct uart_port *port, int flags)
{
	if (flags & UART_CONFIG_TYPE)
		port->type = DSPG_UART_TYPE;
}

static int dspg_uart_verify_port(struct uart_port *port,
				 struct serial_struct *ser)
{
	if (ser->type != PORT_UNKNOWN && ser->type != DSPG_UART_TYPE)
		return -EINVAL;
	return 0;
}

static void dspg_uart_putchar(struct uart_port *port, unsigned char ch)
{
	u16 stat;

	readw_poll_timeout_atomic(port->membase + DSPG_UART_STAT, stat,
				  !(stat & STAT_TX_FULL), 0, 10000);
	dspg_uart_write(port, DSPG_UART_TX_DATA, ch);
}

#ifdef CONFIG_CONSOLE_POLL
static int dspg_uart_poll_get_char(struct uart_port *port)
{
	if (dspg_uart_read(port, DSPG_UART_STAT) & STAT_RX_EMPTY)
		return NO_POLL_CHAR;
	return dspg_uart_read(port, DSPG_UART_RX_DATA) & 0xff;
}
#endif

static const struct uart_ops dspg_uart_ops = {
	.tx_empty	= dspg_uart_tx_empty,
	.set_mctrl	= dspg_uart_set_mctrl,
	.get_mctrl	= dspg_uart_get_mctrl,
	.stop_tx	= dspg_uart_stop_tx,
	.start_tx	= dspg_uart_start_tx,
	.stop_rx	= dspg_uart_stop_rx,
	.break_ctl	= dspg_uart_break_ctl,
	.startup	= dspg_uart_startup,
	.shutdown	= dspg_uart_shutdown,
	.set_termios	= dspg_uart_set_termios,
	.type		= dspg_uart_type,
	.release_port	= dspg_uart_release_port,
	.request_port	= dspg_uart_request_port,
	.config_port	= dspg_uart_config_port,
	.verify_port	= dspg_uart_verify_port,
#ifdef CONFIG_CONSOLE_POLL
	.poll_get_char	= dspg_uart_poll_get_char,
	.poll_put_char	= dspg_uart_putchar,
#endif
};

#ifdef CONFIG_SERIAL_DSPG_CONSOLE
static void dspg_uart_console_write(struct console *co, const char *s,
				    unsigned int count)
{
	struct uart_port *port = &dspg_uart_ports[co->index]->port;
	unsigned long flags;
	bool locked = true;

	if (oops_in_progress)
		locked = uart_port_trylock_irqsave(port, &flags);
	else
		uart_port_lock_irqsave(port, &flags);

	uart_console_write(port, s, count, dspg_uart_putchar);

	if (locked)
		uart_port_unlock_irqrestore(port, flags);
}

static int dspg_uart_console_setup(struct console *co, char *options)
{
	int baud = 115200, bits = 8, parity = 'n', flow = 'n';
	struct dspg_uart *up;

	if (co->index < 0 || co->index >= DSPG_UART_NR)
		return -ENODEV;
	up = dspg_uart_ports[co->index];
	if (!up)
		return -ENODEV;

	if (options)
		uart_parse_options(options, &baud, &parity, &bits, &flow);

	return uart_set_options(&up->port, co, baud, parity, bits, flow);
}

static struct uart_driver dspg_uart_driver;

static struct console dspg_uart_console = {
	.name	= "ttyS",
	.write	= dspg_uart_console_write,
	.device	= uart_console_device,
	.setup	= dspg_uart_console_setup,
	.flags	= CON_PRINTBUFFER,
	.index	= -1,
	.data	= &dspg_uart_driver,
};
#define DSPG_UART_CONSOLE	(&dspg_uart_console)

static void dspg_uart_early_write(struct console *co, const char *s,
				  unsigned int count)
{
	struct earlycon_device *dev = co->data;

	uart_console_write(&dev->port, s, count, dspg_uart_putchar);
}

static int __init dspg_uart_early_setup(struct earlycon_device *dev,
					const char *opt)
{
	if (!dev->port.membase)
		return -ENODEV;

	dev->con->write = dspg_uart_early_write;
	return 0;
}
OF_EARLYCON_DECLARE(dspg_uart, "dspg,uart", dspg_uart_early_setup);
#else
#define DSPG_UART_CONSOLE	NULL
#endif

static struct uart_driver dspg_uart_driver = {
	.owner		= THIS_MODULE,
	.driver_name	= "dspg-uart",
	.dev_name	= "ttyS",
	.nr		= DSPG_UART_NR,
	.cons		= DSPG_UART_CONSOLE,
};

static int dspg_uart_probe(struct platform_device *pdev)
{
	struct device *dev = &pdev->dev;
	struct reset_control *rst;
	struct dspg_uart *up;
	struct resource *res;
	int line, irq, ret;

	line = of_alias_get_id(dev->of_node, "serial");
	if (line < 0)
		line = 0;
	if (line >= DSPG_UART_NR)
		return dev_err_probe(dev, -EINVAL, "invalid line %d\n", line);
	if (dspg_uart_ports[line])
		return dev_err_probe(dev, -EBUSY, "line %d in use\n", line);

	up = devm_kzalloc(dev, sizeof(*up), GFP_KERNEL);
	if (!up)
		return -ENOMEM;

	up->port.membase = devm_platform_get_and_ioremap_resource(pdev, 0,
								  &res);
	if (IS_ERR(up->port.membase))
		return PTR_ERR(up->port.membase);

	irq = platform_get_irq(pdev, 0);
	if (irq < 0)
		return irq;

	up->clk = devm_clk_get_enabled(dev, NULL);
	if (IS_ERR(up->clk))
		return dev_err_probe(dev, PTR_ERR(up->clk), "no clock\n");

	rst = devm_reset_control_get_optional_exclusive_deasserted(dev, NULL);
	if (IS_ERR(rst))
		return dev_err_probe(dev, PTR_ERR(rst), "no reset\n");

	up->port.dev = dev;
	up->port.mapbase = res->start;
	up->port.irq = irq;
	up->port.iotype = UPIO_MEM16;
	up->port.uartclk = clk_get_rate(up->clk);
	up->port.fifosize = DSPG_UART_FIFO;
	up->port.ops = &dspg_uart_ops;
	up->port.flags = UPF_BOOT_AUTOCONF;
	up->port.line = line;
	up->port.has_sysrq = IS_ENABLED(CONFIG_SERIAL_DSPG_CONSOLE);

	dspg_uart_ports[line] = up;
	platform_set_drvdata(pdev, up);

	ret = uart_add_one_port(&dspg_uart_driver, &up->port);
	if (ret)
		dspg_uart_ports[line] = NULL;

	return ret;
}

static void dspg_uart_remove(struct platform_device *pdev)
{
	struct dspg_uart *up = platform_get_drvdata(pdev);

	uart_remove_one_port(&dspg_uart_driver, &up->port);
	dspg_uart_ports[up->port.line] = NULL;
}

static const struct of_device_id dspg_uart_of_match[] = {
	{ .compatible = "dspg,uart" },
	{ }
};
MODULE_DEVICE_TABLE(of, dspg_uart_of_match);

static struct platform_driver dspg_uart_platform_driver = {
	.probe	= dspg_uart_probe,
	.remove	= dspg_uart_remove,
	.driver	= {
		.name		= "dspg-uart",
		.of_match_table	= dspg_uart_of_match,
	},
};

static int __init dspg_uart_init(void)
{
	int ret;

	ret = uart_register_driver(&dspg_uart_driver);
	if (ret)
		return ret;

	ret = platform_driver_register(&dspg_uart_platform_driver);
	if (ret)
		uart_unregister_driver(&dspg_uart_driver);

	return ret;
}
module_init(dspg_uart_init);

static void __exit dspg_uart_exit(void)
{
	platform_driver_unregister(&dspg_uart_platform_driver);
	uart_unregister_driver(&dspg_uart_driver);
}
module_exit(dspg_uart_exit);

MODULE_DESCRIPTION("DSP Group DVF99 UART driver");
MODULE_LICENSE("GPL");
