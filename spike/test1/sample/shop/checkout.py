from shop.discounts import apply_code


def total(cart, code=None):
    amount = cart.subtotal()
    if code:
        amount = apply_code(amount, code)
    return amount
