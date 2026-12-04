"""customer.create and customer.get."""

from ledgerlite.currency.table import is_known
from ledgerlite.tax.rates import jurisdictions

from billing_api.errors import CONFLICT, INVALID, NOT_FOUND, ApiError
from billing_api.store import Customer
from billing_api.wire import text_in


def customer_out(customer):
    return {
        "id": customer.id,
        "name": customer.name,
        "country": customer.country,
        "currency": customer.currency,
    }


def find(store, customer_id):
    if customer_id not in store.customers:
        raise ApiError(NOT_FOUND, "customer %s not found" % customer_id)
    return store.customers[customer_id]


def create(store, request):
    name = text_in(request, "name")
    country = text_in(request, "country").upper()
    currency = text_in(request, "currency").upper()
    if country not in jurisdictions():
        raise ApiError(INVALID, "country %s has no tax rates" % country)
    if not is_known(currency):
        raise ApiError(INVALID, "currency %s is not known" % currency)
    if any(existing.name == name for existing in store.customers.values()):
        raise ApiError(CONFLICT, "a customer named %s already exists" % name)
    customer = Customer("C%04d" % (len(store.customers) + 1), name, country, currency)
    store.customers[customer.id] = customer
    return {"customer": customer_out(customer)}


def get(store, request):
    return {"customer": customer_out(find(store, text_in(request, "id")))}
