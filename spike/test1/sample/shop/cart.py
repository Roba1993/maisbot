from decimal import Decimal


class Cart:
    def __init__(self):
        self._lines = {}

    def add(self, sku, price, qty=1):
        self._lines[sku] = (Decimal(str(price)), qty)

    def remove(self, sku):
        del self._lines[sku]

    def lines(self):
        return [(sku, price, qty) for sku, (price, qty) in self._lines.items()]

    def subtotal(self):
        return sum(price * qty for _, price, qty in self.lines())
